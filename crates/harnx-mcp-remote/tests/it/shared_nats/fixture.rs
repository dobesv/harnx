//! Launches the real `harnx-mcp-remote` binary in its default (shared NATS)
//! mode against a real broker, and talks to it the way a harnx worker does:
//! through the tool registry and tool subjects.

use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use harnx_core::instance::ServerScope;
use harnx_test_bins::NatsServerHandle;
use harnx_toolset::{
    server_identity_token, Registration, ToolErrorPayload, ToolReply, ToolRequest, HDR_CALL_ID,
    HDR_IDEMPOTENCY_KEY,
};
use harnx_toolset_server::{registration_key, TOOL_REGISTRY_BUCKET};
use serde_json::{json, Value};
use tokio::process::{Child, Command};

use crate::common::{capture_stderr, proxy_binary_path, stderr_wait_eof, CapturedStderr};

pub const DEADLINE: Duration = Duration::from_secs(30);

/// A JetStream broker plus a client for the test's own requests.
pub struct Broker {
    _server: NatsServerHandle,
    pub url: String,
    pub client: async_nats::Client,
}

impl Broker {
    /// `None` when `nats-server` isn't installed (CI always installs it).
    pub async fn start() -> Result<Option<Self>> {
        Self::from_server(harnx_test_bins::spawn_nats_server().await?).await
    }

    /// A broker on `port`, for a test that started the binary before it.
    pub async fn on_port(port: u16) -> Result<Option<Self>> {
        Self::from_server(harnx_test_bins::spawn_nats_server_on_port(port).await?).await
    }

    async fn from_server(server: Option<NatsServerHandle>) -> Result<Option<Self>> {
        let Some(server) = server else {
            return Ok(None);
        };
        let client = async_nats::connect(server.url()).await?;
        Ok(Some(Self {
            url: server.url.clone(),
            _server: server,
            client,
        }))
    }

    pub async fn registration(
        &self,
        scope: &ServerScope,
        identity: &str,
    ) -> Result<Option<Registration>> {
        let jetstream = async_nats::jetstream::new(self.client.clone());
        let Ok(store) = jetstream.get_key_value(TOOL_REGISTRY_BUCKET).await else {
            return Ok(None);
        };
        match store.get(registration_key(scope, identity)).await? {
            Some(value) => Ok(Some(serde_json::from_slice(&value)?)),
            None => Ok(None),
        }
    }

    /// Every key in the registry bucket (empty when it doesn't exist).
    pub async fn registry_keys(&self) -> Result<Vec<String>> {
        use futures::TryStreamExt;
        let jetstream = async_nats::jetstream::new(self.client.clone());
        let Ok(store) = jetstream.get_key_value(TOOL_REGISTRY_BUCKET).await else {
            return Ok(Vec::new());
        };
        Ok(store.keys().await?.try_collect().await?)
    }

    pub async fn attachment(&self, url: &str) -> Result<(Vec<u8>, String)> {
        let url = harnx_core::cid_url::CidUrl::parse(url)?;
        let store = async_nats::jetstream::new(self.client.clone())
            .get_object_store(harnx_blob_store::ATTACHMENTS_BUCKET)
            .await?;
        harnx_blob_store::get_media(&store, &url)
            .await?
            .context("stored attachment")
    }
}

/// How to launch one shared-mode process.
pub struct Launch {
    pub name: String,
    pub scope: ServerScope,
    package: Option<String>,
    config: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
}

impl Launch {
    /// `--name <name>` plus `args`, in a fresh scope.
    pub fn new<S: AsRef<str>>(name: &str, args: &[S]) -> Self {
        let mut all = vec!["--name".to_owned(), name.to_owned()];
        all.extend(args.iter().map(|arg| arg.as_ref().to_owned()));
        Self {
            name: name.to_owned(),
            scope: ServerScope::new(),
            package: None,
            config: String::new(),
            args: all,
            env: Vec::new(),
        }
    }

    /// The package/config identity a worker sets on the children it launches.
    pub fn identity(mut self, package: &str, config: &str) -> Self {
        self.package = Some(package.to_owned());
        self.config = config.to_owned();
        self.env(harnx_toolset::HARNX_SERVER_PACKAGE, package)
            .env(harnx_toolset::HARNX_SERVER_CONFIG, config)
    }

    pub fn env(mut self, name: &str, value: &str) -> Self {
        self.env.push((name.to_owned(), value.to_owned()));
        self
    }

    pub fn args(&self) -> &[String] {
        &self.args
    }

    pub fn identity_token(&self) -> String {
        server_identity_token(self.package.as_deref(), &self.config, &self.name)
    }

    /// The binary with a cleared environment, the broker URL and scope, and
    /// piped stderr. No stdio MCP client is attached: this is NATS mode.
    pub fn command(&self, broker: &Broker) -> Result<Command> {
        self.command_at(&broker.url)
    }

    /// [`Launch::command`] against any NATS URL, including one nothing
    /// listens on yet.
    pub fn command_at(&self, nats_url: &str) -> Result<Command> {
        let binary = proxy_binary_path().context("harnx-mcp-remote binary not found")?;
        let mut command = Command::new(binary);
        command
            .args(&self.args)
            .env_clear()
            .env("HARNX_NATS_URL", nats_url)
            .env("HARNX_SERVER_SCOPE", self.scope.as_str())
            .envs(self.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        Ok(command)
    }

    pub fn spawn(self, broker: &Broker) -> Result<Remote> {
        let command = self.command(broker)?;
        self.spawn_command(command)
    }

    pub fn spawn_at(self, nats_url: &str) -> Result<Remote> {
        let command = self.command_at(nats_url)?;
        self.spawn_command(command)
    }

    /// Spawns a caller-built command (for example the OTLP-traced one). The
    /// command must pipe stderr and point at this launch's broker and scope.
    pub fn spawn_command(self, mut command: Command) -> Result<Remote> {
        let mut child = command.spawn().context("spawn harnx-mcp-remote")?;
        let stderr = capture_stderr(child.stderr.take().context("child stderr")?);
        Ok(Remote {
            identity: self.identity_token(),
            launch: self,
            child,
            stderr,
            calls: 0,
        })
    }

    /// Spawns and waits until the registration is published.
    pub async fn start(self, broker: &Broker) -> Result<(Remote, Registration)> {
        let mut remote = self.spawn(broker)?;
        let registration = remote.registration(broker).await?;
        Ok((remote, registration))
    }
}

/// A running shared-mode process.
pub struct Remote {
    pub launch: Launch,
    pub identity: String,
    child: Child,
    pub stderr: CapturedStderr,
    calls: usize,
}

impl Remote {
    /// Waits for the published registration, failing early (with stderr)
    /// when the process exits first.
    pub async fn registration(&mut self, broker: &Broker) -> Result<Registration> {
        let deadline = Instant::now() + DEADLINE;
        loop {
            if let Some(registration) = broker
                .registration(&self.launch.scope, &self.identity)
                .await?
            {
                return Ok(registration);
            }
            if let Some(status) = self.child.try_wait()? {
                stderr_wait_eof(&self.stderr, Duration::from_secs(5)).await;
                anyhow::bail!(
                    "harnx-mcp-remote exited ({status}) before registering:\n{}",
                    self.stderr.text()
                );
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "timed out waiting for registration:\n{}",
                self.stderr.text()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub fn request(&mut self, tool: &str, args: Value) -> ToolRequest {
        self.calls += 1;
        let call_id = format!("call-{}-{}", self.calls, uuid_like());
        ToolRequest {
            user_id: None,
            input_responses: None,
            request_state: None,
            run_context: None,
            replay: None,
            operation_id: call_id.clone(),
            call_id,
            tool: tool.to_owned(),
            args,
            parent_session_id: None,
            parent_agent: None,
            parent_local_session_id: None,
            tool_call_id: None,
            capabilities: Default::default(),
            tool_round: None,
        }
    }

    pub async fn call(&mut self, broker: &Broker, tool: &str, args: Value) -> Result<ToolReply> {
        let request = self.request(tool, args);
        self.send(broker, &request).await
    }

    pub async fn send(&self, broker: &Broker, request: &ToolRequest) -> Result<ToolReply> {
        let mut headers = async_nats::HeaderMap::new();
        headers.insert(HDR_CALL_ID, request.call_id.as_str());
        headers.insert(HDR_IDEMPOTENCY_KEY, request.call_id.as_str());
        let message = broker
            .client
            .send_request(
                self.launch
                    .scope
                    .tool_subject(&self.identity, &request.tool),
                async_nats::Request::new()
                    .headers(headers)
                    .payload(serde_json::to_vec(request)?.into())
                    .timeout(Some(DEADLINE)),
            )
            .await
            .with_context(|| format!("NATS request for {}", request.tool))?;
        serde_json::from_slice(&message.payload).context("decode ToolReply")
    }

    /// SIGTERM, wait for a clean exit, and return all of stderr.
    pub async fn shutdown(mut self) -> Result<String> {
        self.signal("TERM").await?;
        let status = tokio::time::timeout(DEADLINE, self.child.wait())
            .await
            .context("harnx-mcp-remote did not exit after SIGTERM")??;
        anyhow::ensure!(
            stderr_wait_eof(&self.stderr, DEADLINE).await,
            "stderr did not reach EOF"
        );
        anyhow::ensure!(status.success(), "exit {status}:\n{}", self.stderr.text());
        Ok(self.stderr.text())
    }

    /// Waits until stderr holds at least `count` complete lines containing
    /// `needle`, failing early (with stderr) when the process exits first.
    /// Only newline-terminated lines count: the capture reads the pipe in
    /// chunks, so a line can arrive in pieces, and callers go on to assert
    /// on the rest of the matching line.
    pub async fn wait_for_stderr(
        &mut self,
        needle: &str,
        count: usize,
        timeout: Duration,
    ) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            let complete = self
                .stderr
                .text()
                .split_inclusive('\n')
                .filter(|line| line.ends_with('\n') && line.contains(needle))
                .count();
            if complete >= count {
                return Ok(());
            }
            if let Some(status) = self.child.try_wait()? {
                stderr_wait_eof(&self.stderr, Duration::from_secs(5)).await;
                anyhow::bail!(
                    "harnx-mcp-remote exited ({status}) before logging {needle:?} {count} time(s):\n{}",
                    self.stderr.text()
                );
            }
            anyhow::ensure!(
                Instant::now() < deadline,
                "timed out waiting for {needle:?} {count} time(s):\n{}",
                self.stderr.text()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    pub fn is_running(&mut self) -> Result<bool> {
        Ok(self.child.try_wait()?.is_none())
    }

    /// Sends `signal` (a `kill -s` name such as `TERM` or `INT`).
    pub async fn signal(&self, signal: &str) -> Result<()> {
        let pid = self.child.id().context("harnx-mcp-remote already exited")?;
        let delivered = tokio::process::Command::new("kill")
            .args(["-s", signal, &pid.to_string()])
            .status()
            .await?;
        anyhow::ensure!(delivered.success(), "kill -s {signal} failed: {delivered}");
        Ok(())
    }

    /// Waits for the process to exit by itself; returns its status and all
    /// of stderr.
    pub async fn exit(self) -> Result<(std::process::ExitStatus, String)> {
        self.exit_within(DEADLINE).await
    }

    /// [`Remote::exit`] with a tighter bound on the exit itself.
    pub async fn exit_within(
        mut self,
        timeout: Duration,
    ) -> Result<(std::process::ExitStatus, String)> {
        let status = tokio::time::timeout(timeout, self.child.wait())
            .await
            .with_context(|| format!("harnx-mcp-remote did not exit within {timeout:?}"))??;
        anyhow::ensure!(
            stderr_wait_eof(&self.stderr, DEADLINE).await,
            "stderr did not reach EOF"
        );
        Ok((status, self.stderr.text()))
    }
}

fn uuid_like() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    )
}

/// The successful result of a reply, or a failure naming its error.
pub fn ok(reply: ToolReply) -> Result<Value> {
    reply
        .result
        .map_err(|error| anyhow::anyhow!("tool call failed: {error:?}"))
}

/// The error text of a failed reply.
pub fn recoverable(reply: ToolReply) -> Result<String> {
    match reply.result {
        Err(ToolErrorPayload::Recoverable(text)) | Err(ToolErrorPayload::Fatal(text)) => Ok(text),
        other => anyhow::bail!("expected a failed reply, got {other:?}"),
    }
}

pub fn text_args(text: &str) -> Value {
    json!({ "text": text })
}

/// The text of the first content block of a tool result.
pub fn first_text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap_or_default()
}

pub fn tool_names(registration: &Registration) -> Vec<String> {
    let mut names: Vec<String> = registration
        .tools
        .iter()
        .map(|tool| tool.name.clone())
        .collect();
    names.sort();
    names
}

/// Polls `condition` every 20 ms until it holds or [`DEADLINE`] passes.
pub async fn poll_until(condition: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + DEADLINE;
    while Instant::now() < deadline {
        if condition() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    condition()
}
