//! Real-hosting acceptance harness for the spawned `harnx-openapi-tools`
//! binary: a stock `nats-server` (fail, never skip, when the broker binary is
//! missing — these tests are the plan's required acceptance jobs), a spawned
//! server process with the standalone environment an operator provisions, a
//! raw Core NATS request-reply path shaped like a worker's journaled call, and
//! an MCP stdio session. The mock API is `crate::dispatch_recorder`.

// Each integration-test binary includes only the subset of this shared
// harness that it exercises.
#![allow(dead_code)]

mod identity_hosting;
mod mcp_hosting;
mod nats_hosting;

use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use harnx_core::instance::{ServerScope, HARNX_SERVER_SCOPE};
use harnx_toolset::{
    server_identity_token, Registration, ToolReply, ToolRequest, HDR_CALL_ID, HDR_IDEMPOTENCY_KEY,
};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child as TokioChild, ChildStdin, ChildStdout, Command as TokioCommand};

/// Stock 1 MiB `max_payload` these tests must stay under.
pub const STOCK_MAX_PAYLOAD: usize = 1024 * 1024;

// ---------------------------------------------------------------------------
// Broker
// ---------------------------------------------------------------------------

/// Start a real stock `nats-server` (default 1 MiB max payload) through the
/// shared workspace harness. Required acceptance tests fail rather than skip
/// when the binary is missing, so the harness's `None` is an error here.
pub async fn spawn_nats_server() -> Result<harnx_test_bins::NatsServerHandle> {
    harnx_test_bins::spawn_nats_server()
        .await?
        .context("nats-server binary required for hosting acceptance (NATS_SERVER_BIN or PATH)")
}

/// Start the same real broker with a tightened `max_payload`, for proofs that
/// must measure a server against a smaller broker cap than stock.
pub async fn spawn_nats_server_with_max_payload(
    max_payload: usize,
) -> Result<harnx_test_bins::NatsServerHandle> {
    harnx_test_bins::spawn_configured_nats_server(&format!("max_payload: {max_payload}\n"))
        .await?
        .context("nats-server binary required for hosting acceptance (NATS_SERVER_BIN or PATH)")
}

// ---------------------------------------------------------------------------
// Spawned server process
// ---------------------------------------------------------------------------

/// A spawned `harnx-openapi-tools` NATS server with the standalone operator
/// environment. Kill on drop keeps a failing test from leaking processes.
pub struct ServerProcess {
    pub child: TokioChild,
    pub scope: ServerScope,
    pub name: String,
    stderr_buffer: Arc<Mutex<Vec<u8>>>,
}

impl ServerProcess {
    /// Spawn the server against `broker_url`. `args` are the operator's CLI
    /// arguments (spec source, base URL, credentials, ...).
    pub fn spawn_nats(broker_url: &str, args: &[String]) -> Self {
        Self::spawn_nats_with_env(broker_url, args, &[])
    }

    /// Spawn a replacement process under the same journal and registration
    /// scope, as a worker restart would.
    pub fn spawn_nats_in_scope(broker_url: &str, args: &[String], scope: ServerScope) -> Self {
        Self::spawn_nats_with_scope_and_env(broker_url, args, scope, &[])
    }

    /// [`Self::spawn_nats`] plus standalone-environment overrides, applied
    /// after `base_server_command`'s isolation cleanup so a test can prove
    /// environment fallbacks like `HARNX_OPENAPI_BEARER_TOKEN`.
    pub fn spawn_nats_with_env(
        broker_url: &str,
        args: &[String],
        env: &[(String, String)],
    ) -> Self {
        Self::spawn_nats_with_scope_and_env(broker_url, args, ServerScope::new(), env)
    }

    fn spawn_nats_with_scope_and_env(
        broker_url: &str,
        args: &[String],
        scope: ServerScope,
        env: &[(String, String)],
    ) -> Self {
        let name = Self::server_name_from_args(args);
        let mut command = base_server_command(args);
        command
            .env("HARNX_NATS_URL", broker_url)
            .env(HARNX_SERVER_SCOPE, scope.as_str());
        for (key, value) in env {
            command.env(key, value);
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = command.spawn().expect("spawn harnx-openapi-tools");
        let stderr = child.stderr.take().expect("server stderr");
        let stderr_buffer = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&stderr_buffer);
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let mut stderr = stderr;
            let mut chunk = [0u8; 4096];
            loop {
                match stderr.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => sink.lock().unwrap().extend_from_slice(&chunk[..n]),
                }
            }
        });
        Self {
            child,
            scope,
            name,
            stderr_buffer,
        }
    }

    fn server_name_from_args(args: &[String]) -> String {
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            if arg == "--name" {
                if let Some(name) = iter.next() {
                    return name.clone();
                }
            }
            if let Some(name) = arg.strip_prefix("--name=") {
                return name.to_string();
            }
        }
        harnx_openapi_tools::DEFAULT_SERVER_NAME.to_string()
    }

    /// The wire identity token this server registers and subscribes under.
    pub fn identity_token(&self) -> String {
        server_identity_token(None, "", &self.name)
    }

    pub fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.stderr_buffer.lock().unwrap()).into_owned()
    }
}

fn base_server_command(args: &[String]) -> TokioCommand {
    let mut command = TokioCommand::new(env!("CARGO_BIN_EXE_harnx-openapi-tools"));
    command
        .env_remove("HARNX_METRICS_ADDR")
        .env_remove("HARNX_HEALTHZ_ADDR")
        .env_remove("HARNX_SERVER_PACKAGE")
        .env_remove("HARNX_SERVER_CONFIG")
        .env_remove("HARNX_OPENAPI_BEARER_TOKEN")
        .kill_on_drop(true)
        .args(args);
    command
}

// ---------------------------------------------------------------------------
// NATS registration and invocation
// ---------------------------------------------------------------------------

/// The registry KV key this server publishes under.
pub fn registration_key(server: &ServerProcess) -> String {
    format!("{}.{}", server.scope.as_str(), server.identity_token())
}

/// Wait until the server's registration appears, then return its raw KV value
/// bytes and revision. The bytes are exactly what a worker consumes.
pub async fn wait_for_registration(
    client: &async_nats::Client,
    server: &ServerProcess,
) -> Result<(Vec<u8>, u64)> {
    let jetstream = async_nats::jetstream::new(client.clone());
    let key = registration_key(server);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(store) = jetstream
            .get_key_value(harnx_toolset_server::TOOL_REGISTRY_BUCKET)
            .await
        {
            if let Some(entry) = store.entry(&key).await? {
                return Ok((entry.value.to_vec(), entry.revision));
            }
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "timed out waiting for the server registration; stderr: {}",
            server.stderr()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The current registration revision, if the key exists yet.
pub async fn registration_revision(
    client: &async_nats::Client,
    server: &ServerProcess,
) -> Result<Option<u64>> {
    let jetstream = async_nats::jetstream::new(client.clone());
    let Ok(store) = jetstream
        .get_key_value(harnx_toolset_server::TOOL_REGISTRY_BUCKET)
        .await
    else {
        return Ok(None);
    };
    Ok(store
        .entry(&registration_key(server))
        .await?
        .map(|entry| entry.revision))
}

pub fn decode_registration(bytes: &[u8]) -> Registration {
    serde_json::from_slice(bytes)
        .unwrap_or_else(|error| panic!("registration KV value must decode for a worker: {error}"))
}

pub fn tool_request(tool: &str, args: Value) -> ToolRequest {
    // Unique per request: a repeated call_id/Idempotency-Key would be treated
    // as a replay of the first invocation instead of a new call.
    use std::sync::atomic::{AtomicU64, Ordering};
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let call_id = format!("call-{tool}-{}", CALLS.fetch_add(1, Ordering::Relaxed));
    ToolRequest {
        user_id: None,
        input_responses: None,
        request_state: None,
        run_context: None,
        replay: None,
        operation_id: call_id.clone(),
        call_id: call_id.clone(),
        tool: tool.to_string(),
        args,
        parent_session_id: None,
        parent_agent: None,
        parent_local_session_id: None,
        tool_call_id: None,
        capabilities: Default::default(),
        tool_round: None,
    }
}

/// Call a tool on a spawned server the way a worker dispatches a journaled
/// call: one Core NATS request-reply with call id and idempotency headers.
pub async fn call_tool(
    client: &async_nats::Client,
    server: &ServerProcess,
    tool: &str,
    args: Value,
) -> Result<ToolReply> {
    call_tool_request(client, server, tool_request(tool, args)).await
}

/// Send a worker-shaped request without replacing its call/replay identity.
pub async fn call_tool_request(
    client: &async_nats::Client,
    server: &ServerProcess,
    request: ToolRequest,
) -> Result<ToolReply> {
    let identity_token = server.identity_token();
    call_tool_request_with_identity(client, &server.scope, &identity_token, request).await
}

/// Send a worker-shaped request with an already captured server identity.
pub async fn call_tool_request_with_identity(
    client: &async_nats::Client,
    scope: &ServerScope,
    identity_token: &str,
    request: ToolRequest,
) -> Result<ToolReply> {
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(HDR_CALL_ID, request.call_id.as_str());
    headers.insert(HDR_IDEMPOTENCY_KEY, request.call_id.as_str());
    let subject = scope.tool_subject(identity_token, &request.tool);
    // The client's own 10 s request timeout is too short for a server on a
    // loaded machine; this one only guards against a hang.
    let message = client
        .send_request(
            subject,
            async_nats::Request::new()
                .headers(headers)
                .payload(serde_json::to_vec(&request)?.into())
                .timeout(Some(Duration::from_secs(90))),
        )
        .await
        .context("tool request failed")?;
    Ok(serde_json::from_slice(&message.payload)?)
}

// ---------------------------------------------------------------------------
// MCP stdio session
// ---------------------------------------------------------------------------

/// A hand-rolled MCP stdio JSON-RPC session against a spawned server.
pub struct McpStdioSession {
    child: TokioChild,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    next_id: u64,
}

impl McpStdioSession {
    pub fn spawn(args: &[String]) -> Self {
        let mut command = base_server_command(args);
        command
            .arg("--mcp-stdio")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command
            .spawn()
            .expect("spawn harnx-openapi-tools --mcp-stdio");
        let input = child.stdin.take().expect("stdin");
        let output = BufReader::new(child.stdout.take().expect("stdout")).lines();
        Self {
            child,
            input,
            output,
            next_id: 0,
        }
    }

    pub async fn initialize(&mut self) -> Result<Value> {
        let id = self.take_id();
        let init = self
            .request(json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": {"name": "hosting-test", "version": "1"}
                }
            }))
            .await?;
        self.input
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await?;
        self.input.flush().await?;
        Ok(init)
    }

    fn take_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub async fn request(&mut self, request: Value) -> Result<Value> {
        self.input
            .write_all(format!("{request}\n").as_bytes())
            .await?;
        self.input.flush().await?;
        let line = self
            .output
            .next_line()
            .await?
            .context("MCP stdio reply missing")?;
        Ok(serde_json::from_str(&line)?)
    }

    pub async fn tools_list(&mut self) -> Result<Vec<Value>> {
        let id = self.take_id();
        let reply = self
            .request(json!({"jsonrpc": "2.0", "id": id, "method": "tools/list"}))
            .await?;
        Ok(reply["result"]["tools"]
            .as_array()
            .context("tools array")?
            .clone())
    }

    pub async fn tools_call(&mut self, name: &str, arguments: Value) -> Result<Value> {
        self.tools_call_with_meta(name, arguments, json!({})).await
    }

    /// [`Self::tools_call`] with a `params._meta` object, so a test can
    /// request capabilities like `harnx:structured_result` per call.
    pub async fn tools_call_with_meta(
        &mut self,
        name: &str,
        arguments: Value,
        meta: Value,
    ) -> Result<Value> {
        let id = self.take_id();
        let mut params = json!({"name": name, "arguments": arguments});
        params["_meta"] = meta;
        self.request(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": params
        }))
        .await
    }

    /// Close stdin (EOF) and expect a clean exit.
    pub async fn shutdown(mut self) -> Result<()> {
        self.input.shutdown().await?;
        // `shutdown` flushes but does not close the pipe; dropping the
        // handle is what delivers EOF to the server.
        drop(self.input);
        let status = tokio::time::timeout(Duration::from_secs(15), self.child.wait())
            .await
            .context("MCP stdio server did not exit after stdin EOF")??;
        anyhow::ensure!(status.success(), "MCP stdio server exited with {status}");
        Ok(())
    }
}

/// A command for the MCP Streamable HTTP transport, with the same cleaned
/// environment as the NATS server.
pub fn mcp_http_command(args: &[String]) -> TokioCommand {
    base_server_command(args)
}

/// A TCP port the server can bind: bind to port 0, read the port, release.
pub async fn free_tcp_port() -> u16 {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    listener.local_addr().unwrap().port()
}
