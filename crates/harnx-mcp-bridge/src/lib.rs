use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use async_trait::async_trait;
use clap::Parser;
use harnx_core::child_process::ChildProcessManager;
use harnx_core::instance::HARNX_SERVER_SCOPE;
use harnx_nats_common::connect::{HARNX_NATS_PASSWORD_ENV, HARNX_NATS_USER_ENV};
use harnx_toolset::{ToolInvocation, ToolInvokeError, ToolSpec, Toolset};

pub use harnx_toolset_server::result_limits;
pub use message_patches::MessagePatches;

mod message_patches;
use harnx_toolset_server::output_policy::{OutputPolicies, OutputPolicyArgs};
use result_limits::ResultLimits;
use rmcp::handler::client::ClientHandler;
use rmcp::model::{
    CallToolRequestParams, ClientCapabilities, Implementation, InitializeRequestParams, Tool,
};
use rmcp::service::{Peer, RoleClient, ServiceError};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio_util::sync::CancellationToken;

const STDERR_TAIL_LINES: usize = 50;
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(30);
/// Spacing of the "still waiting" notices during a slow handshake.
const HANDSHAKE_PROGRESS_INTERVAL: Duration = Duration::from_secs(5);
const LIST_TOOLS_TIMEOUT: Duration = Duration::from_secs(10);

type StderrTail = Arc<Mutex<VecDeque<String>>>;
type SpawnedChild = (
    ChildProcessManager,
    Child,
    ChildStdin,
    ChildStdout,
    Option<ChildStderr>,
);

/// Command-line spelling of [`harnx_toolset::listing::ListingFormat`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum ListingFormatArg {
    Text,
    Json,
}

impl From<ListingFormatArg> for harnx_toolset::listing::ListingFormat {
    fn from(format: ListingFormatArg) -> Self {
        match format {
            ListingFormatArg::Text => Self::Text,
            ListingFormatArg::Json => Self::Json,
        }
    }
}

/// Command-line arguments for the MCP-to-NATS bridge.
#[derive(Clone, Debug, Parser)]
#[command(trailing_var_arg = true)]
pub struct Args {
    /// Server name used for registration. Required when serving over NATS;
    /// optional for `--list-tools` and `--call-tool`, which do not register.
    #[arg(long)]
    pub name: Option<String>,

    /// Start the wrapped server, print the tools it advertises, and exit
    /// without connecting to NATS.
    ///
    /// Diagnostic for a server that never registers: it separates "the child
    /// does not start", "it starts but never completes the MCP handshake", and
    /// "it works and the problem is elsewhere", which are indistinguishable
    /// from the supervisor's registration timeout alone.
    #[arg(long)]
    pub list_tools: bool,

    /// Output shape of `--list-tools`: a human-readable summary, or one JSON
    /// `ToolListing` document for tooling. Long-only; `-f` is reserved by
    /// the `harnx` CLI.
    #[arg(long, value_enum, default_value = "text", requires = "list_tools")]
    pub format: ListingFormatArg,

    /// Wrapped MCP command followed by its arguments.
    #[arg(required = true, allow_hyphen_values = true)]
    pub child: Vec<String>,

    /// Prometheus metrics endpoint configuration.
    #[command(flatten)]
    pub metrics: harnx_metrics::MetricsFlags,

    /// Healthz readiness endpoint configuration.
    #[command(flatten)]
    pub healthz: harnx_healthz::HealthzFlags,

    /// Enable only tools matching the glob pattern (repeatable).
    /// If set, only enabled tools are registered and invocable.
    #[arg(long = "enable-tool", action = clap::ArgAction::Append)]
    pub enable_tool: Vec<String>,

    /// Call a tool directly and print its JSON result to stdout, then exit.
    /// Requires a tool name; arguments default to `{}` if `--tool-args` is not set.
    /// Incompatible with `--list-tools`.
    #[arg(long = "call-tool", conflicts_with = "list_tools")]
    pub call_tool: Option<String>,

    /// JSON object to pass as the tool arguments when using `--call-tool`.
    /// Must be a JSON object (e.g., `{"path": "/tmp"}`). Defaults to `{}`.
    #[arg(long = "tool-args", requires = "call_tool")]
    pub tool_args: Option<String>,

    /// How oversized tool results are bounded, previewed and retained:
    /// `--max-result-bytes`, `--result-shape`, `--no-retain-result`,
    /// `--no-result-outline` and per-tool `--tool-result-policy`.
    #[command(flatten)]
    pub output: OutputPolicyArgs,

    /// jaq expression that rewrites each `tools/list` result page received
    /// from the wrapped server, before the bridge maps or lists its tools
    /// (repeatable; applied in order). The output must still be a valid MCP
    /// `ListToolsResult`.
    #[arg(long = "tools-list-patch", value_name = "JAQ", action = clap::ArgAction::Append)]
    pub tools_list_patch: Vec<String>,

    /// jaq expression that rewrites each outgoing `tools/call` request params
    /// object (`{name, arguments, _meta, ...}`) just before it is sent
    /// (repeatable; applied in order). An error blocks the call.
    #[arg(long = "tool-call-patch", value_name = "JAQ", action = clap::ArgAction::Append)]
    pub tool_call_patch: Vec<String>,

    /// jaq expression that rewrites each completed `tools/call` result
    /// received from the wrapped server (repeatable; applied in order). The
    /// output must still be a valid MCP `CallToolResult`.
    #[arg(long = "tool-result-patch", value_name = "JAQ", action = clap::ArgAction::Append)]
    pub tool_result_patch: Vec<String>,
}

impl Args {
    /// Parses bridge arguments from the process command line.
    pub fn parse() -> Self {
        <Self as Parser>::parse()
    }

    /// Parses bridge arguments from an argument iterator.
    pub fn parse_from<I, T>(iter: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        <Self as Parser>::parse_from(iter)
    }

    /// The output policies the flags select. Override globs match the same
    /// upstream tool names as `--enable-tool`.
    pub fn output_policies(&self) -> OutputPolicies {
        self.output.policies()
    }

    /// Compile the message patch flags. Errors name the flag and the
    /// expression's 1-based index, never its text.
    pub fn message_patches(&self) -> anyhow::Result<MessagePatches> {
        Ok(MessagePatches::compile(
            &self.tools_list_patch,
            &self.tool_call_patch,
            &self.tool_result_patch,
        )?)
    }
}

/// Connected stdio MCP server and its tool metadata cached at startup.
pub struct BridgeToolset {
    server_name: String,
    cached_tools: Vec<ToolSpec>,
    peer: Peer<RoleClient>,
    child_died: CancellationToken,
    _service_watch: tokio::task::JoinHandle<()>,
    // `None` only for bridges built from an already-connected client service
    // (in-process tests): there is no child process to retire or reap.
    child: Option<Child>,
    // Keep the stable spawning thread alive until after its child is retired.
    process_manager: Option<ChildProcessManager>,
    stderr_tail: StderrTail,
    result_limits: ResultLimits,
    patches: MessagePatches,
}

/// The bridge's advertised tools after the optional enable-tool filter.
pub fn filtered_listing(
    bridge: &BridgeToolset,
    filter: Option<&harnx_toolset_server::globset::GlobSet>,
) -> harnx_toolset::listing::ToolListing {
    let tools = bridge
        .cached_tools()
        .iter()
        .filter(|tool| filter.is_none_or(|set| set.is_match(&tool.name)))
        .cloned()
        .collect::<Vec<_>>();
    harnx_toolset::listing::ToolListing {
        server: bridge.server_name().to_string(),
        tools,
    }
}

/// Inherited variables whose values [`child_runtime_env`] shows.
const SHOWN_ENV: [&str; 6] = [
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "NODE_EXTRA_CA_CERTS",
    "npm_config_registry",
    "npm_config_proxy",
];

/// Summarise the inherited settings that decide whether a wrapped server can
/// reach the network and find its runtime.
///
/// A server that starts in a shell but stalls under the worker differs only by
/// the environment it inherits, and a proxy pointing at a port that is gone
/// makes package managers block silently. URLs are shown without their userinfo,
/// and variables that hold nothing but a credential by name only.
fn child_runtime_env() -> String {
    let mut parts: Vec<String> = SHOWN_ENV
        .iter()
        .filter_map(|name| {
            std::env::var(name)
                .ok()
                .filter(|value| !value.is_empty())
                .map(|value| match *name {
                    // A file path, where an `@` is just part of a name.
                    "NODE_EXTRA_CA_CERTS" => format!("{name}={value}"),
                    _ => format!("{name}={}", without_userinfo(&value)),
                })
        })
        .collect();
    let secretish = ["NPM_TOKEN", "npm_config__auth", "EXA_API_KEY"]
        .iter()
        .filter(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
        .copied()
        .collect::<Vec<_>>();
    if !secretish.is_empty() {
        parts.push(format!("set(no values shown): {}", secretish.join(", ")));
    }
    if parts.is_empty() {
        return "no proxy or registry overrides inherited".to_string();
    }
    format!("inherited {}", parts.join(" "))
}

/// `url` with its userinfo replaced by `***`; the scheme is optional, as it is
/// in proxy variables.
///
/// Cuts at the last `@` anywhere rather than parsing the authority, because a
/// password with an unescaped `/`, `?` or `#` would end the authority early and
/// leak. The cost is hiding the host of a URL with an `@` in its path.
fn without_userinfo(url: &str) -> String {
    let Some((before, host)) = url.rsplit_once('@') else {
        return url.to_string();
    };
    // Only a real scheme is kept: a password can contain `://` too.
    let scheme = before
        .split_once("://")
        .map(|(scheme, _)| scheme)
        .filter(|scheme| {
            scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        });
    match scheme {
        Some(scheme) => format!("{scheme}://***@{host}"),
        None => format!("***@{host}"),
    }
}

/// Report that a handshake is still outstanding, every few seconds.
///
/// Without this a slow start and a wedged one look identical until the 30s
/// timeout, by which point a short-lived front-end has often already exited and
/// taken the evidence with it.
fn spawn_handshake_progress(server_name: &str) -> tokio::task::JoinHandle<()> {
    let server_name = server_name.to_owned();
    tokio::spawn(async move {
        let started = std::time::Instant::now();
        loop {
            tokio::time::sleep(HANDSHAKE_PROGRESS_INTERVAL).await;
            log::warn!(
                "MCP server '{server_name}': still waiting for the MCP handshake after {:.0}s",
                started.elapsed().as_secs_f64()
            );
        }
    })
}

/// The worker identity a bridge must not pass on.
///
/// The bridge is the process that registers over NATS; everything below it
/// speaks MCP on stdio. Leaking these lets a descendant conclude it was
/// launched by a worker and switch to a NATS protocol — `harnx-proxy-auth`,
/// run as a stdio hook by a sandbox shim, does exactly that and then never
/// answers the stdio handshake, so the wrapped server is never launched at all.
const WORKER_NATS_ENV: [&str; 5] = [
    HARNX_SERVER_SCOPE,
    "HARNX_NATS_URL",
    "HARNX_NATS_TOKEN",
    HARNX_NATS_USER_ENV,
    HARNX_NATS_PASSWORD_ENV,
];

async fn spawn_child(
    server_name: &str,
    program: &str,
    args: &[String],
) -> anyhow::Result<SpawnedChild> {
    let mut command = Command::new(program);
    for name in WORKER_NATS_ENV {
        command.env_remove(name);
    }
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    harnx_telemetry::forward_otel_env_without_credentials(&mut command);
    let manager = ChildProcessManager::new();
    let mut child = manager
        .spawn(command)
        .await
        .with_context(|| format!("Failed to spawn MCP server '{server_name}'"))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow!("MCP server '{server_name}' stdin not piped"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("MCP server '{server_name}' stdout not piped"))?;
    let stderr = child.stderr.take();
    Ok((manager, child, stdin, stdout, stderr))
}

fn spawn_stderr_reader(server_name: &str, stderr: Option<ChildStderr>) -> StderrTail {
    let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_TAIL_LINES)));
    if let Some(stderr) = stderr {
        let reader_server_name = server_name.to_owned();
        let reader_tail = Arc::clone(&stderr_tail);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                log::debug!("[mcp:{reader_server_name}] {line}");
                let mut tail = reader_tail.lock().unwrap_or_else(|err| err.into_inner());
                if tail.len() == STDERR_TAIL_LINES {
                    tail.pop_front();
                }
                tail.push_back(line);
            }
        });
    }
    stderr_tail
}

async fn connect_and_list_tools(
    server_name: &str,
    stdin: ChildStdin,
    stdout: ChildStdout,
    stderr_tail: &StderrTail,
    patches: &MessagePatches,
) -> anyhow::Result<(
    rmcp::service::RunningService<RoleClient, BridgeClientHandler>,
    Vec<ToolSpec>,
)> {
    let transport =
        rmcp::transport::async_rw::AsyncRwTransport::<RoleClient, _, _>::new(stdout, stdin);
    // MRTR (SEP-2322) rides the 2026-07-28 protocol revision, which has no
    // `initialize` handshake: a client reaches it through `server/discover`.
    // Auto mode probes discover first and falls back to the legacy handshake
    // for old servers, so MRTR-capable peers negotiate input_required while
    // legacy peers keep working unchanged.
    let lifecycle = rmcp::service::ClientLifecycleMode::Auto {
        // Newest-first ladder. A server that answers `server/discover` with
        // UNSUPPORTED_PROTOCOL_VERSION lists its supported revisions in the
        // error, and rmcp's retry loop steps down this ladder until a
        // candidate is accepted; without the ladder the first rejection
        // would abort as a version mismatch. `select_protocol_version`
        // still picks the newest shared revision for the session itself.
        preferred_versions: vec![
            rmcp::model::ProtocolVersion::LATEST,
            rmcp::model::ProtocolVersion::V_2025_11_25,
            rmcp::model::ProtocolVersion::V_2025_06_18,
            rmcp::model::ProtocolVersion::V_2025_03_26,
            rmcp::model::ProtocolVersion::V_2024_11_05,
        ],
        // A legacy peer has no discover, so the fallback `initialize` must
        // request a handshake-era revision instead of the discover-era
        // LATEST; the peer answers with its own version either way.
        legacy_version: Some(rmcp::model::ProtocolVersion::V_2025_11_25),
    };
    let service = match tokio::time::timeout(
        INITIALIZE_TIMEOUT,
        rmcp::service::serve_client_with_lifecycle(BridgeClientHandler, transport, lifecycle),
    )
    .await
    {
        Err(_) => bail!(
            "MCP server '{}' timed out during initialization (30s){}",
            server_name,
            render_stderr_tail(stderr_tail)
        ),
        Ok(Err(err)) => {
            return Err(anyhow::Error::from(err)).with_context(|| {
                format!(
                    "Failed to initialize MCP client for server '{}'{}",
                    server_name,
                    render_stderr_tail(stderr_tail)
                )
            });
        }
        Ok(Ok(service)) => service,
    };

    let cached_tools = list_and_map_tools(&service, server_name, stderr_tail, patches).await?;
    Ok((service, cached_tools))
}

/// List the wrapped server's tools and cache them as harnx `ToolSpec`s.
///
/// A server that negotiated the MCP 2026-07-28 revision can answer any
/// `tools/call` with an MRTR `input_required` round (SEP-2322 declares the
/// capability at server level, not per tool), so every tool of such a server
/// is stamped `harnx:input_required` and the runtime opens the durable
/// challenge path for them. Servers on older revisions never challenge, so
/// their tools stay unstamped and a stray challenge would degrade to the
/// compatibility error instead of suspending.
///
/// `--tools-list-patch` rewrites the page as received, before any mapping; a
/// failing patch fails the listing like an upstream error would.
async fn list_and_map_tools(
    service: &rmcp::service::RunningService<RoleClient, BridgeClientHandler>,
    server_name: &str,
    stderr_tail: &StderrTail,
    patches: &MessagePatches,
) -> anyhow::Result<Vec<ToolSpec>> {
    let mrtr_capable = service
        .peer()
        .peer_info()
        .is_some_and(|info| info.protocol_version >= rmcp::model::ProtocolVersion::V_2026_07_28);
    let listed = match tokio::time::timeout(
        LIST_TOOLS_TIMEOUT,
        service.peer().list_tools(Default::default()),
    )
    .await
    {
        Err(_) => bail!(
            "MCP server '{}' timed out listing tools (10s){}",
            server_name,
            render_stderr_tail(stderr_tail)
        ),
        Ok(Err(err)) => {
            return Err(anyhow::Error::from(err)).with_context(|| {
                format!(
                    "Failed to list tools for MCP server '{}'{}",
                    server_name,
                    render_stderr_tail(stderr_tail)
                )
            });
        }
        Ok(Ok(result)) => result,
    };
    let listed = patches
        .patch_list(listed)
        .with_context(|| format!("Failed to list tools for MCP server '{server_name}'"))?;
    Ok(listed
        .tools
        .into_iter()
        .map(|tool| map_tool(tool, mrtr_capable))
        .collect())
}

fn watch_service(
    service: rmcp::service::RunningService<RoleClient, BridgeClientHandler>,
    server_name: String,
    stderr_tail: StderrTail,
) -> (CancellationToken, tokio::task::JoinHandle<()>) {
    let child_died = CancellationToken::new();
    let watch_token = child_died.clone();
    // Observe transport closure without moving the process handle out of BridgeToolset.
    let service_watch = tokio::spawn(async move {
        let reason = service.waiting().await;
        log::warn!(
            "MCP server '{server_name}' connection closed ({reason:?}){}",
            render_stderr_tail(&stderr_tail)
        );
        watch_token.cancel();
    });
    (child_died, service_watch)
}

/// Spawns the wrapped server, logging what will run and as which process.
async fn launch_child(server_name: &str, child_argv: &[String]) -> anyhow::Result<SpawnedChild> {
    let (program, args) = child_argv
        .split_first()
        .ok_or_else(|| anyhow!("MCP server '{}' command is empty", server_name))?;
    log::info!(
        "MCP server '{server_name}': starting {}",
        shell_words::join(child_argv)
    );
    log::info!("MCP server '{server_name}': {}", child_runtime_env());
    // Resolve argv[0] the way the OS will. A wrapper shim earlier on PATH
    // than the real binary is invisible in the command line but changes what
    // actually runs, and a shim that prints anything of its own corrupts a
    // stdio protocol before the server it wraps ever speaks.
    log::info!(
        "MCP server '{server_name}': '{program}' resolves to {}",
        which::which(program)
            .map(|path| path.display().to_string())
            .unwrap_or_else(|error| format!("<unresolved: {error}>"))
    );
    let spawned = spawn_child(server_name, program, args).await?;
    // The pid makes a stalled handshake inspectable from outside: the child
    // is a launcher like `npx`, so knowing which process to look at is the
    // difference between "it is slow" and a `/proc` answer for why.
    log::info!(
        "MCP server '{server_name}': child pid {}",
        spawned
            .1
            .id()
            .map(|pid| pid.to_string())
            .unwrap_or_else(|| "unknown".to_string())
    );
    Ok(spawned)
}

/// Stops a child whose startup failed, keeping the startup error as the cause.
async fn retire_after_failure(
    manager: &ChildProcessManager,
    child: &mut Child,
    error: anyhow::Error,
) -> anyhow::Error {
    match retire_child(manager, child).await {
        Ok(()) => error,
        Err(cleanup) => error.context(format!("MCP child cleanup also failed: {cleanup:#}")),
    }
}

impl BridgeToolset {
    /// Spawns a stdio MCP server, initializes its client connection, and lists tools once.
    pub async fn new(
        server_name: impl Into<String>,
        child_argv: Vec<String>,
    ) -> anyhow::Result<Self> {
        Self::new_with_patches(server_name, child_argv, MessagePatches::default()).await
    }

    /// Like [`BridgeToolset::new`], with `patches` applied to the tool
    /// listing and to every later `tools/call` request and result.
    pub async fn new_with_patches(
        server_name: impl Into<String>,
        child_argv: Vec<String>,
        patches: MessagePatches,
    ) -> anyhow::Result<Self> {
        let server_name = server_name.into();
        let (manager, mut child, stdin, stdout, stderr) =
            launch_child(&server_name, &child_argv).await?;
        let stderr_tail = spawn_stderr_reader(&server_name, stderr);
        let handshake = std::time::Instant::now();
        let progress = spawn_handshake_progress(&server_name);
        let connected =
            connect_and_list_tools(&server_name, stdin, stdout, &stderr_tail, &patches).await;
        progress.abort();
        let (service, cached_tools) = match connected {
            Ok(connected) => connected,
            Err(error) => return Err(retire_after_failure(&manager, &mut child, error).await),
        };
        log::info!(
            "MCP server '{server_name}': handshake completed in {:.1}s",
            handshake.elapsed().as_secs_f64()
        );

        log::info!(
            "MCP server '{server_name}': ready with {} tool(s)",
            cached_tools.len()
        );
        let peer = service.peer().clone();
        let (child_died, service_watch) =
            watch_service(service, server_name.clone(), Arc::clone(&stderr_tail));

        Ok(Self {
            result_limits: ResultLimits::default(),
            server_name,
            cached_tools,
            peer,
            child_died,
            _service_watch: service_watch,
            child: Some(child),
            process_manager: Some(manager),
            stderr_tail,
            patches,
        })
    }

    /// Build a bridge from an already-initialized MCP client service, with no
    /// child process to manage.
    ///
    /// Production bridges go through [`BridgeToolset::new`], which spawns and
    /// owns the stdio child. This constructor serves in-process uses: tests
    /// wire the client end of an in-memory MCP hop, and embedding code can
    /// supply its own transport. The tool cache and MRTR opt-in stamping are
    /// identical to `new`.
    // qual:api reason: "In-process adoption seam for embedders that own the
    // client transport; the shipped bridge binary uses `new` (child stdio),
    // so the only in-repo callers are the in-memory MRTR hop tests."
    pub async fn from_service(
        service: rmcp::service::RunningService<RoleClient, BridgeClientHandler>,
        server_name: impl Into<String>,
    ) -> anyhow::Result<Self> {
        let server_name = server_name.into();
        let stderr_tail: StderrTail = Arc::new(Mutex::new(VecDeque::new()));
        let patches = MessagePatches::default();
        let cached_tools =
            list_and_map_tools(&service, &server_name, &stderr_tail, &patches).await?;
        let peer = service.peer().clone();
        let (child_died, service_watch) =
            watch_service(service, server_name.clone(), stderr_tail.clone());
        Ok(Self {
            result_limits: ResultLimits::default(),
            server_name,
            cached_tools,
            peer,
            child_died,
            _service_watch: service_watch,
            child: None,
            process_manager: None,
            stderr_tail,
            patches,
        })
    }

    /// Retire and reap the wrapped process before a standalone diagnostic exits.
    pub async fn shutdown(&mut self) -> anyhow::Result<()> {
        let result = match (&self.process_manager, &mut self.child) {
            (Some(manager), Some(child)) => retire_child(manager, child).await,
            // Bridges built with `from_service` own no child process.
            (None, None) => Ok(()),
            _ => anyhow::bail!("bridge child state is inconsistent"),
        };
        self._service_watch.abort();
        result
    }

    /// Server name used for toolset registration.
    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    /// Tool metadata returned by the child's initial tools/list response.
    pub fn cached_tools(&self) -> &[ToolSpec] {
        &self.cached_tools
    }

    /// Client peer connected to the wrapped MCP server.
    pub fn peer(&self) -> &Peer<RoleClient> {
        &self.peer
    }

    /// Current bounded tail of child stderr, oldest line first.
    pub fn stderr_tail(&self) -> Vec<String> {
        self.stderr_tail
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// Process ID of the wrapped MCP server, when available.
    pub fn child_id(&self) -> Option<u32> {
        self.child.as_ref().and_then(Child::id)
    }

    /// Token cancelled when the wrapped server's MCP transport closes.
    pub fn child_died_token(&self) -> CancellationToken {
        self.child_died.clone()
    }
}

/// Runs the call patch unless the call is already cancelled, and drops the
/// call if it was cancelled while the patch ran. The patch is synchronous
/// work on the invoking task, so nothing else notices a cancel during it.
fn patch_unless_cancelled(
    cancel: &CancellationToken,
    params: CallToolRequestParams,
    patch: impl FnOnce(CallToolRequestParams) -> Result<CallToolRequestParams, ToolInvokeError>,
) -> Result<CallToolRequestParams, ToolInvokeError> {
    let cancelled = || ToolInvokeError::Recoverable("call cancelled".into());
    if cancel.is_cancelled() {
        return Err(cancelled());
    }
    let params = patch(params)?;
    if cancel.is_cancelled() {
        return Err(cancelled());
    }
    Ok(params)
}

fn prepare_call_tool_params(
    tool: &str,
    arguments: Option<serde_json::Map<String, Value>>,
    structured_result: bool,
) -> CallToolRequestParams {
    let mut params = CallToolRequestParams::new(tool.to_owned());
    if let Some(arguments) = arguments {
        params = params.with_arguments(arguments);
    }
    if structured_result {
        params.meta.get_or_insert_default().insert(
            harnx_toolset::CAPABILITY_STRUCTURED_RESULT.to_owned(),
            Value::Bool(true),
        );
    }
    harnx_telemetry::propagate::inject_current_into_mcp(&mut params);
    params
}

#[async_trait]
impl Toolset for BridgeToolset {
    fn instructions_template(&self) -> Option<String> {
        let info = self.peer.peer_info()?;
        info.meta
            .as_ref()?
            .get(harnx_toolset::INSTRUCTIONS_TEMPLATE_META_KEY)?
            .as_str()
            .map(str::to_owned)
    }

    fn name(&self) -> &str {
        &self.server_name
    }

    fn tools(&self) -> Vec<ToolSpec> {
        self.cached_tools.clone()
    }

    async fn invoke(
        &self,
        tool: &str,
        args: Value,
        cancel: CancellationToken,
    ) -> Result<Value, ToolInvokeError> {
        let result = self
            .dispatch(tool, args, CallExtras::default(), cancel)
            .await?;
        self.result_limits.normalize_tool(tool, result, None).await
    }

    async fn invoke_with_context(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Value, ToolInvokeError> {
        let structured_result = invocation.context.wants_structured_result();
        let session = invocation
            .context
            .invoking_session
            .map(|session| harnx_core::cid_url::SessionRef::new(session.agent, session.session_id))
            .transpose()
            .map_err(|error| {
                ToolInvokeError::Recoverable(format!("invalid caller session: {error}"))
            })?;
        let result = self
            .dispatch(
                &invocation.tool,
                invocation.args,
                CallExtras {
                    input_responses: invocation.context.input_responses,
                    request_state: invocation.context.request_state,
                    structured_result,
                },
                invocation.cancel,
            )
            .await?;
        self.result_limits
            .normalize_tool(&invocation.tool, result, session.as_ref())
            .await
    }
}

/// What a `tools/call` carries beside the tool name and arguments.
#[derive(Default)]
struct CallExtras {
    /// Accepted answers to the latest tool challenge, on a rerun.
    input_responses: std::collections::BTreeMap<String, harnx_toolset::ToolInputResponse>,
    /// Opaque state the latest challenge asked to have echoed back.
    request_state: Value,
    /// Whether the caller wants the result's data in `structuredContent`.
    structured_result: bool,
}

impl BridgeToolset {
    /// Configure result limits and optional existing serving storage connection.
    pub fn with_result_limits(mut self, limits: ResultLimits) -> Self {
        self.result_limits = limits;
        self
    }

    /// One `tools/call` round over MCP.
    ///
    /// A rerun after a tool challenge carries the latest challenge's accepted
    /// responses and opaque state (MRTR `inputResponses` / `requestState`,
    /// SEP-2322) beside the arguments, never inside them. An MRTR
    /// `input_required` answer from the server suspends the call as a harnx
    /// challenge; kinds harnx cannot show (sampling, roots, URL elicitation)
    /// and multi-request results fail with a clear recoverable error instead
    /// of a silent success.
    async fn dispatch(
        &self,
        tool: &str,
        args: Value,
        extras: CallExtras,
        cancel: CancellationToken,
    ) -> Result<Value, ToolInvokeError> {
        let CallExtras {
            input_responses,
            request_state,
            structured_result,
        } = extras;
        let arguments = match args {
            Value::Object(arguments) => Some(arguments),
            Value::Null => None,
            _ => {
                return Err(ToolInvokeError::Recoverable(
                    "MCP tool arguments must be a JSON object or null".into(),
                ));
            }
        };
        let mut params = prepare_call_tool_params(tool, arguments, structured_result);
        if !input_responses.is_empty() {
            params.input_responses = Some(harnx_toolset_server::mrtr::responses_to_mrtr(
                &input_responses,
            ));
        }
        if !request_state.is_null() {
            params.request_state =
                harnx_toolset_server::mrtr::request_state_from_value(&request_state)
                    .map_err(ToolInvokeError::Recoverable)?;
        }

        // Last step before rmcp: the patch sees harnx's `_meta` and MRTR fields.
        let params = patch_unless_cancelled(&cancel, params, |params| {
            self.patches.patch_call(params).map_err(|error| {
                let message = format!("MCP tools/call was not sent: {error}");
                // The requested tool name isn't logged: it is caller-chosen and
                // unchecked here. See `docs/configuration/tool-servers.md`.
                log::warn!("MCP server '{}': {message}", self.server_name);
                ToolInvokeError::Recoverable(message)
            })
        })?;
        self.invoke_cancellable(params, cancel).await
    }
    async fn invoke_cancellable(
        &self,
        params: CallToolRequestParams,
        cancel: CancellationToken,
    ) -> Result<Value, ToolInvokeError> {
        use rmcp::model::{CallToolRequest, ClientRequest, ServerResult};
        let mut request = self
            .peer
            .send_cancellable_request(
                ClientRequest::CallToolRequest(CallToolRequest::new(params)),
                rmcp::service::PeerRequestOptions::no_options(),
            )
            .await
            .map_err(map_service_error(self))?;
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                harnx_toolset::cleanup::unconfirmed("MCP cancellation notified best-effort; remote shutdown not confirmed");
                // Close this receiver first. Typed cancellation unregisters RMCP's
                // request waiter; a late response cannot affect any other call.
                // Sending the notification is not a remote shutdown receipt.
                request.rx.close();
                let _ = tokio::time::timeout(Duration::from_millis(250), request.cancel(Some("invocation cancelled".into()))).await;
                return Err(ToolInvokeError::Recoverable("invocation cancelled".into()));
            }
            result = &mut request.rx => result.map_err(|_| ToolInvokeError::Fatal(format!(
                "MCP server '{}' exited during call",
                self.server_name
            ))).and_then(|result| result.map_err(map_service_error(self)))?,
        };
        match result {
            ServerResult::CallToolResult(result) => {
                let result = self.patches.patch_result(result).map_err(|error| {
                    let message = format!("MCP tools/call result was discarded: {error}");
                    log::warn!("MCP server '{}': {message}", self.server_name);
                    ToolInvokeError::Recoverable(message)
                })?;
                serde_json::to_value(result).map_err(|_| {
                    ToolInvokeError::Recoverable("MCP tool result is not serializable".into())
                })
            }
            ServerResult::InputRequiredResult(input_required) => {
                harnx_toolset_server::mrtr::challenge_from_mrtr(&input_required)
                    .map(|challenge| Err(ToolInvokeError::InputRequired(Box::new(challenge))))
                    .unwrap_or_else(|error| Err(ToolInvokeError::Recoverable(error)))
            }
            _ => Err(ToolInvokeError::Recoverable(
                "unexpected MCP response for tools/call".into(),
            )),
        }
    }
}

/// Map transport-level service errors onto harnx tool errors, with the
/// transport-lost cleanup notice kept for the fatal arm.
fn map_service_error<'a>(
    bridge: &'a BridgeToolset,
) -> impl Fn(rmcp::service::ServiceError) -> ToolInvokeError + 'a {
    move |err| match err {
        ServiceError::TransportClosed | ServiceError::TransportSend(_) => {
            harnx_toolset::cleanup::unconfirmed(
                "MCP transport lost; remote operation shutdown unconfirmed",
            );
            ToolInvokeError::Fatal(format!(
                "MCP server '{}' exited during call",
                bridge.server_name
            ))
        }
        err => ToolInvokeError::Recoverable(err.to_string()),
    }
}

async fn retire_child(manager: &ChildProcessManager, child: &mut Child) -> anyhow::Result<()> {
    // Stop descendants before try_wait can reap an exited launcher and lose its PGID.
    let group_stop = manager.stop_process_group(child);
    if child
        .try_wait()
        .context("poll MCP child during cleanup")?
        .is_none()
    {
        child.start_kill().context("stop MCP child")?;
    }
    child.wait().await.context("reap MCP child")?;
    group_stop.context("stop MCP child process group")
}

fn map_tool(mut tool: Tool, requests_input: bool) -> ToolSpec {
    // MCP metadata may supply server instructions, but cannot claim the
    // worker's built-in subagent presentation or replace canonical tool help.
    if let Some(meta) = &mut tool.meta {
        meta.0
            .remove(harnx_toolset::SUBAGENT_MODEL_DESCRIPTION_META_KEY);
    }
    // A harnx toolset served over MCP sets `harnx:output_schema` itself and
    // that value wins; any other server's `outputSchema` fills the gap as a
    // summary, because the spec rides in every registration record.
    let output_schema = tool.output_schema.take();
    let annotations = tool.annotations.as_ref();
    // MCP tool listings have no timeout field; harnx tool servers advertise
    // their request-timeout policy in `_meta`
    // (`harnx_toolset::TOOL_TIMEOUT_META_KEY`). Servers that advertise nothing
    // keep `None`, which the runtime resolves to its default request backstop —
    // third-party deadlines are not disabled globally by the bridge.
    let timeout_secs = tool
        .meta
        .as_ref()
        .and_then(|meta| harnx_toolset::advertised_timeout_secs(&meta.0));
    // MRTR is a server-level capability (SEP-2322): a server that negotiated
    // the 2026-07-28 revision may challenge on any tool, so every tool of
    // such a server declares `harnx:input_required` and the runtime opens
    // the durable challenge path for it.
    let spec = ToolSpec {
        cancellation_guarantee: Default::default(),
        name: tool.name.into(),
        description: tool
            .description
            .map_or_else(String::new, |value| value.into_owned()),
        input_schema: Value::Object((*tool.input_schema).clone()),
        idempotent_hint: annotations
            .and_then(|value| value.idempotent_hint)
            .unwrap_or(false),
        read_only_hint: annotations
            .and_then(|value| value.read_only_hint)
            .unwrap_or(false),
        timeout_secs,
        meta: tool.meta.map(|m| m.0),
    };
    let spec = match output_schema {
        Some(schema) => spec.with_summarized_output_schema(&Value::Object((*schema).clone())),
        None => spec,
    };
    if requests_input {
        spec.with_input_required()
    } else {
        spec
    }
}

fn render_stderr_tail(stderr_tail: &StderrTail) -> String {
    let tail = stderr_tail.lock().unwrap_or_else(|err| err.into_inner());
    if tail.is_empty() {
        String::new()
    } else {
        format!(
            "\nChild stderr tail:\n{}",
            tail.iter().cloned().collect::<Vec<_>>().join("\n")
        )
    }
}

/// Client handler for wrapped servers.
pub struct BridgeClientHandler;

impl ClientHandler for BridgeClientHandler {
    fn get_info(&self) -> InitializeRequestParams {
        InitializeRequestParams::new(
            ClientCapabilities::default(),
            Implementation::new("harnx-mcp-bridge", env!("CARGO_PKG_VERSION")),
        )
    }
}

#[cfg(test)]
mod child_env_tests;
#[cfg(test)]
mod instruction_tests;
#[cfg(test)]
mod mrtr_tests;
#[cfg(test)]
mod patch_cancel_tests;
#[cfg(test)]
mod structured_result_tests;
#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::BridgeToolset;
    // Only the unix tests list a real child process's tools, so on other
    // platforms nothing here calls `filtered_listing` and `-D warnings`
    // rejects the import.
    #[cfg(unix)]
    use super::filtered_listing;
    use super::{map_tool, prepare_call_tool_params, Args};
    use opentelemetry::global;
    use opentelemetry::trace::{TraceContextExt, TracerProvider as _};
    use opentelemetry_sdk::propagation::TraceContextPropagator;
    use opentelemetry_sdk::trace::SdkTracerProvider;
    use rmcp::model::RequestParamsMeta;
    use tracing_opentelemetry::OpenTelemetrySpanExt;
    use tracing_subscriber::layer::SubscriberExt;

    #[test]
    fn call_tool_params_carry_active_trace_id() {
        harnx_core::require_nextest();
        global::set_text_map_propagator(TraceContextPropagator::new());
        let provider = SdkTracerProvider::builder().build();
        let tracer = provider.tracer("mcp-bridge-propagation-test");
        let subscriber =
            tracing_subscriber::registry().with(tracing_opentelemetry::layer().with_tracer(tracer));

        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!("mcp_bridge_propagation_test");
            let _entered = span.enter();
            let expected_trace_id = tracing::Span::current()
                .context()
                .span()
                .span_context()
                .trace_id();
            assert_ne!(expected_trace_id, opentelemetry::trace::TraceId::INVALID);

            let params = prepare_call_tool_params(
                "test_tool",
                serde_json::json!({ "value": 1 }).as_object().cloned(),
                false,
            );
            let traceparent = params.traceparent().expect("traceparent in MCP _meta");
            assert!(
                traceparent.starts_with(&format!("00-{expected_trace_id}-")),
                "traceparent {traceparent} did not carry trace ID {expected_trace_id}"
            );
        });
    }

    #[test]
    fn prepare_call_tool_params_marks_a_structured_result_request() {
        harnx_core::require_nextest();
        global::set_text_map_propagator(TraceContextPropagator::new());
        let provider = SdkTracerProvider::builder().build();
        let tracer = provider.tracer("mcp-bridge-structured-result-test");
        let subscriber =
            tracing_subscriber::registry().with(tracing_opentelemetry::layer().with_tracer(tracer));
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!("mcp_bridge_structured_result_test");
            let _entered = span.enter();
            let key = harnx_toolset::CAPABILITY_STRUCTURED_RESULT;
            let params = prepare_call_tool_params("test_tool", None, true);
            let meta = params.meta.as_ref().expect("request _meta");
            assert_eq!(meta.get(key), Some(&serde_json::Value::Bool(true)));
            assert!(
                params.traceparent().is_some(),
                "traceparent stays beside it"
            );

            let params = prepare_call_tool_params("test_tool", None, false);
            let meta = params.meta.as_ref().expect("request _meta");
            assert!(meta.get(key).is_none());
        });
    }

    #[test]
    fn args_parse_enable_tool_space_and_equals_forms() {
        let args = Args::parse_from([
            "mcp-bridge",
            "--enable-tool",
            "search",
            "--enable-tool=exec*",
            "echo",
        ]);
        assert_eq!(args.enable_tool, vec!["search", "exec*"]);
        assert_eq!(args.child, vec!["echo"]);
    }

    #[test]
    fn args_default_result_limit_is_128_kib() {
        let args = Args::parse_from(["mcp-bridge", "--", "echo"]);
        assert_eq!(super::result_limits::DEFAULT_MAX_RESULT_BYTES, 131_072);
        assert_eq!(
            args.output.max_result_bytes,
            super::result_limits::DEFAULT_MAX_RESULT_BYTES
        );
        let args = Args::parse_from(["mcp-bridge", "--max-result-bytes", "262144", "--", "echo"]);
        assert_eq!(args.output.max_result_bytes, 262_144);
    }

    #[test]
    fn filtered_tool_specs_include_only_matching_globs() {
        let patterns = vec!["search".to_owned(), "exec*".to_owned()];
        let filter = harnx_toolset_server::compile_enable_globs(&patterns)
            .unwrap()
            .unwrap();
        let specs = ["search", "exec", "exec_shell", "echo"]
            .into_iter()
            .map(|name| harnx_toolset::ToolSpec {
                name: name.to_owned(),
                description: String::new(),
                input_schema: serde_json::Value::Null,
                cancellation_guarantee: Default::default(),
                idempotent_hint: false,
                read_only_hint: false,
                timeout_secs: None,
                meta: None,
            })
            .collect::<Vec<_>>();
        let enabled = specs
            .iter()
            .filter(|spec| filter.is_match(&spec.name))
            .map(|spec| spec.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(enabled, ["search", "exec", "exec_shell"]);
    }

    #[test]
    fn list_tools_parses_without_a_name_but_serving_still_needs_one() {
        let listing = Args::parse_from(["bridge", "--list-tools", "--", "npx", "-y", "srv"]);
        assert!(listing.list_tools);
        assert_eq!(listing.name, None);
        assert_eq!(listing.child, vec!["npx", "-y", "srv"]);

        let serving = Args::parse_from(["bridge", "--name", "exa", "--", "npx", "-y", "srv"]);
        assert!(!serving.list_tools);
        assert_eq!(serving.name.as_deref(), Some("exa"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn list_tools_reports_the_wrapped_server_inventory() {
        let Some(binary) = plans_tools_binary() else {
            eprintln!("skipping: harnx-plans-tools not built");
            return;
        };
        let bridge = BridgeToolset::new(
            "diag",
            vec![binary.display().to_string(), "--mcp-stdio".to_string()],
        )
        .await
        .expect("wrap plans tools");

        let report = filtered_listing(&bridge, None).render_text();
        assert!(report.starts_with("MCP server 'diag':"), "{report}");
        assert!(report.contains("list_plans"), "{report}");
        // Hints come from the child's advertised metadata, not from defaults.
        assert!(report.contains("[read-only]"), "{report}");
    }

    /// A sandbox shim in the child chain runs `harnx-proxy-auth` as a stdio
    /// hook, and that binary switches to a NATS protocol when it finds a
    /// worker's identity in the environment — leaving the shim waiting on a
    /// stdio reply that never comes, so the wrapped server never starts.
    #[cfg(unix)]
    #[tokio::test]
    async fn wrapped_child_does_not_inherit_the_workers_nats_identity() {
        harnx_core::require_nextest();
        let Some(binary) = plans_tools_binary() else {
            eprintln!("skipping: harnx-plans-tools not built");
            return;
        };
        // SAFETY: nextest gives this test its own process.
        unsafe {
            std::env::set_var("HARNX_NATS_URL", "nats://127.0.0.1:1");
            std::env::set_var("HARNX_NATS_TOKEN", "unused");
            std::env::set_var("HARNX_NATS_USER", "app");
            std::env::set_var("HARNX_NATS_PASSWORD", "hunter2");
            std::env::set_var(super::HARNX_SERVER_SCOPE, "worker-instance");
        }

        // Stands in for the shim: refuse to exec the real server if any of the
        // worker's identity survived into the child.
        let guard = format!(
            r#"if [ -n "${{HARNX_NATS_URL:-}}${{HARNX_NATS_TOKEN:-}}${{HARNX_SERVER_SCOPE:-}}" ] ||
                  [ -n "${{HARNX_NATS_USER:-}}${{HARNX_NATS_PASSWORD:-}}" ]; then exit 3; fi
               exec {} --mcp-stdio"#,
            binary.display()
        );
        let bridge =
            BridgeToolset::new("scrubbed", vec!["sh".to_string(), "-c".to_string(), guard])
                .await
                .expect("child starts only when the worker identity is scrubbed");

        assert!(!bridge.cached_tools().is_empty());
    }

    #[cfg(unix)]
    fn plans_tools_binary() -> Option<std::path::PathBuf> {
        let dir = harnx_core::bin_dir_of_exe(&std::env::current_exe().ok()?);
        let binary = dir.join("harnx-plans-tools");
        binary.is_file().then_some(binary)
    }

    #[test]
    fn arg_parses_child_command_and_flags_after_separator() {
        let args = Args::parse_from([
            "harnx-mcp-bridge",
            "--name",
            "plans",
            "--",
            "harnx-plans-tools",
            "--mcp-stdio",
            "--enable-tool",
            "list_plans",
        ]);

        assert_eq!(args.name.as_deref(), Some("plans"));
        assert_eq!(
            args.child,
            [
                "harnx-plans-tools",
                "--mcp-stdio",
                "--enable-tool",
                "list_plans"
            ]
        );
    }

    #[test]
    fn arg_parses_child_command_without_child_arguments() {
        let args = Args::parse_from([
            "harnx-mcp-bridge",
            "--name",
            "plans",
            "--",
            "harnx-plans-tools",
        ]);

        assert_eq!(args.name.as_deref(), Some("plans"));
        assert_eq!(args.child, ["harnx-plans-tools"]);
    }

    #[test]
    fn maps_child_tool_meta_into_tool_spec() {
        let meta = rmcp::model::MetaObject(
            serde_json::json!({ "call_template": "Running {{name}}" })
                .as_object()
                .expect("meta object")
                .clone(),
        );
        let tool =
            rmcp::model::Tool::new("echo", "Echo input", serde_json::Map::new()).with_meta(meta);

        let spec = map_tool(tool, false);

        assert_eq!(spec.name, "echo");
        assert_eq!(
            spec.meta
                .as_ref()
                .and_then(|meta| meta.get("call_template"))
                .and_then(serde_json::Value::as_str),
            Some("Running {{name}}")
        );
    }

    fn schema_object() -> serde_json::Map<String, serde_json::Value> {
        serde_json::json!({"type": "object", "properties": {
            "count": {"type": "integer", "description": "how many\nmore detail"},
            "inner": {"type": "object", "properties": {"deep": {"type": "string"}}},
        }})
        .as_object()
        .expect("schema object")
        .clone()
    }

    #[test]
    fn maps_child_output_schema_into_meta() {
        let key = harnx_toolset::OUTPUT_SCHEMA_META_KEY;
        let schema = serde_json::json!({"type": "object", "properties": {
            "count": {"type": "integer", "description": "how many"},
            "inner": {"type": "object"},
        }});

        let bare = rmcp::model::Tool::new("echo", "Echo input", serde_json::Map::new())
            .with_raw_output_schema(std::sync::Arc::new(schema_object()));
        assert_eq!(
            map_tool(bare, false).output_schema(),
            Some(&schema),
            "a tool with no meta gets one"
        );

        let with_meta = tool_with_meta(serde_json::json!({ "call_template": "x" }))
            .with_raw_output_schema(std::sync::Arc::new(schema_object()));
        let spec = map_tool(with_meta, false);
        assert_eq!(spec.output_schema(), Some(&schema));
        assert!(spec.meta.as_ref().unwrap().contains_key("call_template"));

        let none = map_tool(tool_with_meta(serde_json::json!({ "a": 1 })), false);
        assert!(none.meta.as_ref().unwrap().get(key).is_none());

        let own = serde_json::json!({"type": "object", "properties": {"own": {"type": "string"}}});
        let child_set = tool_with_meta(serde_json::json!({ key: own.clone() }))
            .with_raw_output_schema(std::sync::Arc::new(schema_object()));
        assert_eq!(map_tool(child_set, false).output_schema(), Some(&own));
    }

    fn tool_with_meta(meta: serde_json::Value) -> rmcp::model::Tool {
        let meta = rmcp::model::MetaObject(meta.as_object().expect("meta object").clone());
        rmcp::model::Tool::new("echo", "Echo input", serde_json::Map::new()).with_meta(meta)
    }

    /// The bridged route's request deadline comes from the wrapped server's
    /// advertised policy. A harnx bash server advertises `timeout_secs: 0` for
    /// spawn so its nested `wait: {}` (120-second server-side default) is not
    /// cut off by the runtime's 60-second backstop before the first
    /// execution_id-bearing response can return.
    #[test]
    fn map_tool_propagates_advertised_timeout_policy() {
        assert_eq!(
            map_tool(
                tool_with_meta(serde_json::json!({
                    "call_template": "Spawn {{command}}",
                    "timeout_secs": 0
                })),
                false
            )
            .timeout_secs,
            Some(0)
        );
        assert_eq!(
            map_tool(
                tool_with_meta(serde_json::json!({ "timeout_secs": 45 })),
                false
            )
            .timeout_secs,
            Some(45)
        );
        // Servers that advertise nothing keep the caller's default backstop.
        assert_eq!(
            map_tool(
                rmcp::model::Tool::new("echo", "Echo input", serde_json::Map::new()),
                false
            )
            .timeout_secs,
            None
        );
        assert_eq!(
            map_tool(
                tool_with_meta(serde_json::json!({
                    "call_template": "x"
                })),
                false
            )
            .timeout_secs,
            None
        );
        // Malformed policy values are ignored rather than disabling a deadline.
        assert_eq!(
            map_tool(
                tool_with_meta(serde_json::json!({
                    "timeout_secs": "forever"
                })),
                false
            )
            .timeout_secs,
            None
        );
        assert_eq!(
            map_tool(
                tool_with_meta(serde_json::json!({ "timeout_secs": 1.5 })),
                false
            )
            .timeout_secs,
            None
        );
        assert_eq!(
            map_tool(
                tool_with_meta(serde_json::json!({ "timeout_secs": -1 })),
                false
            )
            .timeout_secs,
            None
        );
    }

    /// Full stdio route against a real bash MCP server: the cached ToolSpecs
    /// must carry the bash toolset's native request-timeout policy, so the
    /// NATS registration built from them gives spawn/wait/exec no elapsed
    /// deadline while short-lived tools keep the default backstop.
    #[cfg(unix)]
    #[tokio::test]
    async fn bridged_bash_tools_carry_native_timeout_policy() {
        let Some(binary) = bash_tools_binary() else {
            eprintln!("skipping: harnx-bash-tools not built");
            return;
        };
        let bridge = BridgeToolset::new(
            "bash",
            vec![
                binary.display().to_string(),
                "--mcp-stdio".to_owned(),
                "--no-sandbox".to_owned(),
            ],
        )
        .await
        .expect("connect to bash MCP server");

        let spec_timeout = |name: &str| {
            bridge
                .cached_tools()
                .iter()
                .find(|tool| tool.name == name)
                .map(|tool| tool.timeout_secs)
                .unwrap_or_else(|| panic!("bridged tool '{name}' missing"))
        };

        // Native policy (builtin_tool_specs): spawn/wait/exec disable the
        // elapsed deadline. A spawn whose nested wait uses the 240-second
        // default must therefore return its first response with an
        // execution_id instead of hitting the former 60-second NATS deadline.
        assert_eq!(spec_timeout("spawn"), Some(0));
        assert_eq!(spec_timeout("wait"), Some(0));
        assert_eq!(spec_timeout("exec"), Some(0));
        // Tools the native toolset leaves on the caller's backstop keep it.
        assert_eq!(spec_timeout("status"), None);
        assert_eq!(spec_timeout("terminate"), None);
        assert_eq!(spec_timeout("read_exec_log"), None);
        assert_eq!(spec_timeout("rollback_file"), None);
    }

    #[cfg(unix)]
    fn bash_tools_binary() -> Option<std::path::PathBuf> {
        let dir = harnx_core::bin_dir_of_exe(&std::env::current_exe().ok()?);
        let binary = dir.join("harnx-bash-tools");
        binary.is_file().then_some(binary)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn caches_raw_plans_tool_specs() {
        let plans_binary = option_env!("CARGO_BIN_EXE_harnx-plans-tools")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                let mut path = std::env::current_exe().expect("locate current test executable");
                path = harnx_core::bin_dir_of_exe(&path);
                path.join("harnx-plans-tools")
            });
        assert!(
            plans_binary.is_file(),
            "harnx-plans-tools binary missing at {}; build it before this test",
            plans_binary.display()
        );
        let bridge = BridgeToolset::new(
            "plans",
            vec![plans_binary.display().to_string(), "--mcp-stdio".to_owned()],
        )
        .await
        .expect("connect to plans MCP server");

        assert_eq!(bridge.cached_tools().len(), 15);
        assert!(bridge
            .cached_tools()
            .iter()
            .any(|tool| tool.name == "list_plans"));
        assert!(bridge.cached_tools().iter().all(|tool| {
            !tool.name.starts_with("plans_")
                && tool
                    .input_schema
                    .as_object()
                    .is_some_and(|schema| !schema.is_empty())
        }));
    }

    #[cfg(unix)]
    fn plans_command() -> Vec<String> {
        let plans_binary = option_env!("CARGO_BIN_EXE_harnx-plans-tools")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                let mut path = std::env::current_exe().expect("locate current test executable");
                path = harnx_core::bin_dir_of_exe(&path);
                path.join("harnx-plans-tools")
            });
        assert!(
            plans_binary.is_file(),
            "harnx-plans-tools binary missing at {}; build it before this test",
            plans_binary.display()
        );
        vec![plans_binary.display().to_string(), "--mcp-stdio".to_owned()]
    }

    #[cfg(unix)]
    fn process_exists(pid: u32) -> bool {
        // SAFETY: signal 0 only checks whether the process exists.
        let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
        result == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_bridge_terminates_child() {
        let bridge = BridgeToolset::new("plans", plans_command())
            .await
            .expect("connect to plans MCP server");
        let pid = bridge.child_id().expect("child process ID");

        drop(bridge);

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while process_exists(pid) {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("child should exit after bridge drop");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn child_death_cancels_token() {
        let bridge = BridgeToolset::new("plans", plans_command())
            .await
            .expect("connect to plans MCP server");
        let pid = bridge.child_id().expect("child process ID");
        let child_died = bridge.child_died_token();

        // SAFETY: pid belongs to the child held by bridge.
        assert_eq!(unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) }, 0);
        tokio::time::timeout(std::time::Duration::from_secs(5), child_died.cancelled())
            .await
            .expect("child death token should fire");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn invokes_raw_child_tools_and_validates_arguments_and_cancellation() {
        use harnx_toolset::{ToolInvokeError, Toolset};
        use tokio_util::sync::CancellationToken;

        let bridge = BridgeToolset::new("plans", plans_command())
            .await
            .expect("connect to plans MCP server");

        let result = bridge
            .invoke(
                "list_plans",
                serde_json::json!({}),
                CancellationToken::new(),
            )
            .await
            .expect("invoke plans list_plans");
        assert!(result
            .get("content")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|content| !content.is_empty()));

        let bad_arguments = bridge
            .invoke(
                "list_plans",
                serde_json::json!([]),
                CancellationToken::new(),
            )
            .await;
        assert!(matches!(
            bad_arguments,
            Err(ToolInvokeError::Recoverable(message))
                if message == "MCP tool arguments must be a JSON object or null"
        ));

        let cancel = CancellationToken::new();
        cancel.cancel();
        let cancelled = bridge
            .invoke("list_plans", serde_json::json!({}), cancel)
            .await;
        assert!(matches!(
            cancelled,
            Err(ToolInvokeError::Recoverable(message)) if message == "call cancelled"
        ));
    }
}
