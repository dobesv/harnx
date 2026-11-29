//! Managed-start acceptance for the shipped `example_config/jira-openapi`
//! wrappers (T4): the real stock broker, the real spawned `harnx-openapi-tools`
//! server started by the same `ToolServerSupervisor` the worker daemon uses,
//! and the shipped BashKit/Monty wrapper files loaded verbatim from
//! `example_config/` — never test-typed copies.
//!
//! One common mock-API/broker harness backs every test here, following the
//! `script_tools.rs` fixture pattern. These are the plan's required acceptance
//! jobs: a missing `nats-server` fails the test instead of skipping it.

use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use futures_util::StreamExt;
use harnx_core::abort::create_abort_signal;
use harnx_core::instance::ServerScope;
use harnx_core::script_tool::ScriptToolDefinition;
use harnx_core::tool::{ToolCall, ToolDeclaration};
use harnx_engine::tool::eval_tool_calls;
use harnx_runtime::bash_provider::BashEvalContextSlot;
use harnx_runtime::config::{
    Agent, AgentConfig, Config, ConfigLock, ToolServerConfig, HARNX_NATS_TOKEN_ENV,
    HARNX_NATS_URL_ENV,
};
use harnx_runtime::nats_worker::{ToolServerStartConfig, ToolServerSupervisor};
use harnx_runtime::server_identity::ServerIdentity;
use harnx_runtime::tool::{build_tool_eval_context, BuildToolEvalContextParams, ToolEvalContext};
use harnx_runtime::tool_context::refresh_nats_tool_declarations;
use harnx_toolset::{server_identity_token, Registration};
use harnx_toolset_server::{registration_key, TOOL_REGISTRY_BUCKET};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::bash_script_mode::{workspace_binary, EnvGuard};
use crate::common;

const TOKEN: &str = "openapi-wrappers-test-token";
const PACKAGE: &str = "jira-openapi";
const STOCK_MAX_PAYLOAD: usize = 1024 * 1024;
const CATALOG_SIZE: usize = 630;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crates/<crate> sits two levels below the workspace root")
        .to_path_buf()
}

fn shipped_package_dir() -> PathBuf {
    workspace_root().join("example_config").join(PACKAGE)
}

fn jira_fixture() -> PathBuf {
    workspace_root().join("crates/harnx-openapi-tools/tests/fixtures/jira-swagger-v3.json")
}

// ---------------------------------------------------------------------
// Mock Jira API
// ---------------------------------------------------------------------

/// One recorded upstream request.
#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    target: String,
    authorization: Option<String>,
}

/// Minimal loopback HTTP/1.1 Jira API: records requests, serves two canned
/// 200 responses, and can be flipped to answer every request with a 404 so a
/// wrapper's recoverable-failure path can be exercised against the real
/// hosted server.
struct MockApi {
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    fail_all: Arc<AtomicBool>,
    port: u16,
}

const MYSELF_BODY: &str = r#"{"name":"","displayName":"Jira Service Account","emailAddress":"svc@example.com","accountId":"acc-1"}"#;
const MYSELF_NO_EMAIL_BODY: &str =
    r#"{"name":"","displayName":"Jira Service Account","emailAddress":null,"accountId":"acc-1"}"#;
const ISSUE_BODY: &str = r#"{"key":"PROJ-1","fields":{"summary":"Curated wrapper example","status":{"name":"In Progress"}}}"#;

impl MockApi {
    async fn spawn() -> Result<Self> {
        Self::spawn_with_myself_body(MYSELF_BODY).await
    }

    async fn spawn_with_myself_body(myself_body: &'static str) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .context("bind mock Jira API")?;
        let port = listener.local_addr()?.port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let fail_all = Arc::new(AtomicBool::new(false));
        let api = Self {
            requests: requests.clone(),
            fail_all: fail_all.clone(),
            port,
        };
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let (requests, fail_all) = (requests.clone(), fail_all.clone());
                tokio::spawn(async move {
                    if let Err(error) = serve_request(stream, requests, fail_all, myself_body).await
                    {
                        eprintln!("mock api error: {error:#}");
                    }
                });
            }
        });
        Ok(api)
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn fail_all(&self) {
        self.fail_all.store(true, Ordering::SeqCst);
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }
}

async fn serve_request(
    mut stream: TcpStream,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    fail_all: Arc<AtomicBool>,
    myself_body: &'static str,
) -> Result<()> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    // Read through the end of the headers; the wrapper calls are all GETs
    // without a body.
    loop {
        let read = stream.read(&mut chunk).await?;
        anyhow::ensure!(read > 0, "client closed before headers finished");
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    let head = String::from_utf8_lossy(&buffer);
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split(' ');
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    let authorization = lines.find_map(|line| {
        line.split_once(':').and_then(|(name, value)| {
            if name.trim().eq_ignore_ascii_case("Authorization") {
                Some(value.trim().to_string())
            } else {
                None
            }
        })
    });

    let (status, body) = if fail_all.load(Ordering::SeqCst) {
        (
            "404 Not Found",
            r#"{"errors":{"issue":"Issue does not exist"}}"#.to_string(),
        )
    } else if target.starts_with("/rest/api/3/myself") {
        ("200 OK", myself_body.to_string())
    } else if target.starts_with("/rest/api/3/issue/") {
        ("200 OK", ISSUE_BODY.to_string())
    } else {
        (
            "404 Not Found",
            r#"{"errors":{"path":"Unknown route"}}"#.to_string(),
        )
    };
    requests.lock().unwrap().push(RecordedRequest {
        method,
        target,
        authorization,
    });
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    Ok(())
}

// ---------------------------------------------------------------------
// Shipped configuration
// ---------------------------------------------------------------------

/// Load the shipped `tool_servers/jira.yaml` and rewrite only what a test
/// environment must provide: the binary path, the spec file, the API origin,
/// and the credential source. The shipped OAuth flags (file-only secret) are
/// replaced with a test bearer token because the mock API is loopback; the
/// remaining shipped values (`--name`, allow-header, scopes) are exercised
/// as-is. The rewrite errors on unexpected drift instead of silently
/// patching an unknown shape.
fn shipped_server_config(mock_url: &str, package: Option<&str>) -> Result<ToolServerConfig> {
    let path = shipped_package_dir().join("tool_servers/jira.yaml");
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("read shipped server config {}", path.display()))?;
    let value: serde_yaml::Value = serde_yaml::from_str(&text)?;
    let mut server: ToolServerConfig = serde_json::from_value(serde_json::to_value(value)?)?;
    anyhow::ensure!(
        server.command == "harnx-openapi-tools",
        "shipped command changed: {}",
        server.command
    );
    // The config loader derives a server's name from its file stem; the
    // shipped file is `tool_servers/jira.yaml`, so the stem must stay `jira`
    // or every identity and model-facing name changes with it.
    anyhow::ensure!(
        path.file_stem().and_then(|stem| stem.to_str()) == Some("jira"),
        "shipped server file moved: {}",
        path.display()
    );
    server.name = "jira".to_string();
    server.command = workspace_binary("harnx-openapi-tools")?
        .to_string_lossy()
        .into_owned();
    server.package = package.map(str::to_string);

    // Value flags the test rewrites; everything else passes through shipped.
    let mut saw_shipped_spec = false;
    let mut args: Vec<String> = Vec::new();
    let mut skip_next = false;
    for arg in server.args.iter() {
        if skip_next {
            skip_next = false;
            // Operator-provisioned in real deployments; the test supplies the
            // pinned fixture and the loopback mock API.
            if arg == "/etc/harnx/specs/jira-swagger-v3.json" {
                saw_shipped_spec = true;
            }
            continue;
        }
        match arg.as_str() {
            "--spec" | "--base-url" => {
                skip_next = true;
                let value = if arg == "--spec" {
                    jira_fixture().to_string_lossy().into_owned()
                } else {
                    mock_url.to_string()
                };
                args.push(arg.clone());
                args.push(value);
            }
            // The mock API takes a plain bearer token; the shipped OAuth
            // client-credential flags cannot run against it.
            "--oauth-token-url"
            | "--oauth-client-id"
            | "--oauth-client-secret-file"
            | "--oauth-scope" => {
                skip_next = true;
            }
            _ => args.push(arg.clone()),
        }
    }
    anyhow::ensure!(saw_shipped_spec, "shipped --spec value changed");
    args.push("--bearer-token".to_string());
    args.push(TOKEN.to_string());
    // The mock API is loopback: a private destination needs explicit
    // operator permission, as the shipped README documents.
    args.push("--allow-destination".to_string());
    args.push("127.0.0.1".to_string());
    server.args = args;
    Ok(server)
}

/// The shipped wrapper definitions, parsed verbatim from
/// `example_config/jira-openapi/script_tools/*.yaml` — the same files an
/// operator installs.
fn shipped_script_tools() -> Result<Vec<ScriptToolDefinition>> {
    let dir = shipped_package_dir().join("script_tools");
    let mut definitions = Vec::new();
    for name in ["jira_me.yaml", "jira_issue_summary.yaml"] {
        let path = dir.join(name);
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("read shipped wrapper {}", path.display()))?;
        let value: serde_yaml::Value = serde_yaml::from_str(&text)?;
        definitions.push(serde_json::from_value(serde_json::to_value(value)?)?);
    }
    Ok(definitions)
}

const WRAPPER_USE_TOOLS: &str = "---\nuse_tools: [jira_me, jira_issue_summary]\n---\n\n";

// ---------------------------------------------------------------------
// Managed-start fixture
// ---------------------------------------------------------------------

struct OpenapiFixture {
    api: MockApi,
    config: Arc<ConfigLock>,
    ctx: Arc<ToolEvalContext>,
    registration: Registration,
    registration_bytes: usize,
    _supervisor: ToolServerSupervisor,
    _env: EnvGuard,
    _broker: common::NatsServerHandle,
}

/// One common harness: stock broker, loopback mock API, the shipped server
/// config started through the same supervisor as worker managed auto-start,
/// then a real discovery refresh into a config whose agent selects only the
/// shipped wrappers.
async fn start_openapi_fixture(package: Option<&str>, api: MockApi) -> Result<OpenapiFixture> {
    let Some(broker) = common::spawn_nats_server_with_options(common::SpawnNatsServerOptions {
        auth_token: Some(TOKEN.to_string()),
    })
    .await?
    else {
        // Required acceptance: fail, never skip, without the broker.
        anyhow::bail!("nats-server binary required for the shipped wrapper acceptance");
    };
    let env = EnvGuard::install(&[
        (HARNX_NATS_URL_ENV, broker.url()),
        (HARNX_NATS_TOKEN_ENV, TOKEN),
    ]);

    let server = shipped_server_config(&api.url(), package)?;
    let mut config = Config::default();
    config.set_script_tool_definitions(&shipped_script_tools()?)?;
    let agent_name = match package {
        Some(package) => format!("{package}/worker"),
        None => "worker".to_string(),
    };
    config.agent = Some(Agent::new(AgentConfig::from_markdown(
        &agent_name,
        WRAPPER_USE_TOOLS,
    )?));
    config.tool_servers = vec![server];
    let config = Arc::new(ConfigLock::new(config));

    // Managed auto-start selection, the same function worker startup uses:
    // selecting only the wrappers must still pull in the jira server behind
    // their `tools:` selectors (cold-start, script-tools decision 13).
    let selected = harnx_runtime::nats_worker::configured_worker_services_for_test(&config);
    assert_eq!(
        selected.len(),
        1,
        "one server must auto-start: {selected:?}"
    );
    assert_eq!(
        selected[0].name, "jira",
        "the shipped jira server must start"
    );

    let instance_id = ServerScope::new();
    // The identity a spawned server registers under: its package, the config
    // name the supervisor passes via HARNX_SERVER_CONFIG, and its `--name`.
    let identity = server_identity_token(package, "jira", "jira");
    let client = async_nats::ConnectOptions::new()
        .token(TOKEN.to_string())
        .connect(broker.url())
        .await?;
    let start =
        ToolServerStartConfig::new(client.clone(), instance_id.clone(), broker.url(), TOKEN)
            .inheriting_child_output();
    let supervisor =
        ToolServerSupervisor::start_local_with_timeout(start, &selected, Duration::from_secs(120))
            .await?;

    let store = async_nats::jetstream::new(client.clone())
        .get_key_value(TOOL_REGISTRY_BUCKET)
        .await?;
    let key = registration_key(&instance_id, &identity);
    let deadline = Instant::now() + Duration::from_secs(120);
    let (registration_bytes, registration) = loop {
        if let Some(entry) = store.entry(&key).await? {
            let bytes = entry.value.to_vec();
            // The exact bytes a worker consumes: the serialized registration
            // value, decoded like the provider does.
            let decoded: Registration = serde_json::from_slice(&bytes)
                .context("registration KV value must decode for a worker")?;
            break (bytes.len(), decoded);
        }
        anyhow::ensure!(Instant::now() < deadline, {
            let mut keys = String::new();
            let mut iter = store.keys().await?;
            while let Some(key) = iter.next().await {
                match key {
                    Ok(key) => {
                        keys.push_str(&key);
                        keys.push('\n');
                    }
                    Err(error) => keys.push_str(&format!("list error: {error}\n")),
                }
            }
            format!("shipped jira server never registered under {key}; bucket keys:\n{keys}")
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
    };

    // The agent loop refreshes declarations before tool rounds; so must this.
    refresh_nats_tool_declarations(&config, &instance_id).await;

    let slot = Arc::new(BashEvalContextSlot::default());
    let mut params = BuildToolEvalContextParams::new(&config, &instance_id);
    params.bash_context_slot = Some(slot.clone());
    // Thread the agent's `use_tools` selectors and package the same way a real
    // tool round does, so the context this fixture hands out is the one the
    // engine would run for this agent.
    params.agent_use_tools = Some("jira_me,jira_issue_summary");
    params.current_agent_package = package.map(str::to_string);
    let ctx = Arc::new(build_tool_eval_context(params).await);
    slot.set(&ctx);

    Ok(OpenapiFixture {
        api,
        config,
        ctx,
        registration,
        registration_bytes,
        _supervisor: supervisor,
        _env: env,
        _broker: broker,
    })
}

async fn eval_one(ctx: &ToolEvalContext, name: &str, arguments: Value) -> Value {
    let mut results = eval_tool_calls(
        ctx,
        vec![ToolCall::new(
            name.to_string(),
            arguments,
            Some(format!("{name}-1")),
            None,
        )],
        &create_abort_signal(),
    )
    .await
    .expect("tool round evaluates");
    assert_eq!(results.len(), 1, "one {name} call, one result");
    results.remove(0).output
}

fn display_text(output: &Value) -> String {
    harnx_core::tool::extract_user_display_text(output)
        .unwrap_or_else(|| serde_json::to_string_pretty(output).unwrap())
}

fn is_error(output: &Value) -> bool {
    output["is_error"] == true
}

fn nats_declarations(config: &ConfigLock) -> Vec<ToolDeclaration> {
    config.read().nats_tool_declarations.read().clone()
}

/// The 630-operation catalog the worker consumes: serialized registration
/// bytes under the stock 1 MiB broker cap, unique model-safe names, and
/// post-core declarations for every operation.
fn assert_catalog(config: &ConfigLock, registration: &Registration, bytes: usize) {
    assert!(
        bytes < STOCK_MAX_PAYLOAD,
        "serialized registration {bytes} bytes must stay under the stock 1 MiB max_payload"
    );
    assert_eq!(
        registration.tools.len(),
        CATALOG_SIZE,
        "the full default catalog registers"
    );
    let declarations = nats_declarations(config);
    assert_eq!(declarations.len(), CATALOG_SIZE, "refresh serves all 630");
    let mut names = std::collections::BTreeSet::new();
    for declaration in &declarations {
        let name = declaration.name.as_str();
        assert!(
            name.starts_with("jira_") && name.len() <= 64,
            "model-facing name {name} must be server-prefixed and within 64 characters"
        );
        assert!(names.insert(name.to_string()), "duplicate name {name}");
        // Post-core: every refreshed declaration carries a converted JSON
        // schema, exactly what a tool round hands the model.
        assert_eq!(
            declaration
                .parameters
                .as_value()
                .get("type")
                .and_then(Value::as_str),
            Some("object"),
            "declaration {name} must be a post-core object schema"
        );
    }
    assert!(names.contains("jira_getCurrentUser"));
    assert!(names.contains("jira_getIssue"));
}

// ---------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------

/// Standalone/unqualified view: the shipped wrappers execute against the
/// mock API through managed auto-start, consume the four-field JSON
/// envelope, carry the operator credential upstream, and keep the raw
/// catalog hidden from the model while the wrappers still call it.
#[tokio::test(flavor = "multi_thread")]
async fn shipped_wrappers_execute_with_raw_tools_hidden() -> Result<()> {
    let api = MockApi::spawn().await?;
    let fixture = start_openapi_fixture(None, api).await?;

    assert_catalog(
        &fixture.config,
        &fixture.registration,
        fixture.registration_bytes,
    );

    // Raw tools hidden from the model: the same selection the worker applies
    // for an agent's `use_tools` — `select_tools_for_package` — lists only
    // the two wrappers. The 630 raw `jira_*` names the catalog serves never
    // reach the model's tool list, while the wrappers' allowlists still
    // dispatch to them (below).
    let selectors = ["jira_me".to_string(), "jira_issue_summary".to_string()];
    let model_visible = fixture
        .config
        .read()
        .select_tools_for_package(&selectors, None);
    let visible: Vec<&str> = model_visible
        .iter()
        .map(|declaration| declaration.name.as_str())
        .collect();
    assert!(
        visible.contains(&"jira_me") && visible.contains(&"jira_issue_summary"),
        "both wrappers must be model-visible: {visible:?}"
    );
    let raw_visible: Vec<&str> = visible
        .iter()
        .filter(|name| {
            name.starts_with("jira_") && !matches!(**name, "jira_me" | "jira_issue_summary")
        })
        .copied()
        .collect();
    assert!(
        raw_visible.is_empty(),
        "the raw catalog must stay hidden from the model: {raw_visible:?}"
    );

    // BashKit wrapper: success JSON consumption through the real hosting path.
    let me = eval_one(&fixture.ctx, "jira_me", json!({})).await;
    assert!(!is_error(&me), "{me}");
    let text = display_text(&me);
    assert_eq!(
        text.trim(),
        "Jira Service Account <svc@example.com>",
        "the wrapper must use Cloud displayName and include a present email: {text}"
    );

    // Monty wrapper: same consumption from a Python dict envelope.
    let summary = eval_one(
        &fixture.ctx,
        "jira_issue_summary",
        json!({"issue": "PROJ-1"}),
    )
    .await;
    assert!(!is_error(&summary), "{summary}");
    let text = display_text(&summary);
    assert_eq!(
        text.trim(),
        "PROJ-1: Curated wrapper example [In Progress]",
        "the wrapper must read the envelope body: {text}"
    );

    // Both upstream calls carried the operator's bearer token.
    let requests = fixture.api.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].target, "/rest/api/3/myself");
    assert_eq!(requests[1].target, "/rest/api/3/issue/PROJ-1");
    for request in &requests {
        assert_eq!(
            request.authorization.as_deref(),
            Some(format!("Bearer {TOKEN}").as_str()),
            "every upstream call carries the operator credential"
        );
    }
    Ok(())
}

/// The Jira Cloud profile can omit email for privacy. The shipped wrapper
/// prints the display name without empty angle brackets or a placeholder email.
#[tokio::test(flavor = "multi_thread")]
async fn shipped_jira_profile_wrapper_handles_null_email() -> Result<()> {
    let api = MockApi::spawn_with_myself_body(MYSELF_NO_EMAIL_BODY).await?;
    let fixture = start_openapi_fixture(None, api).await?;

    let me = eval_one(&fixture.ctx, "jira_me", json!({})).await;
    assert!(!is_error(&me), "{me}");
    let text = display_text(&me);
    assert_eq!(text.trim(), "Jira Service Account", "{text}");
    assert!(!text.contains('@') && !text.contains('<'), "{text}");
    let requests = fixture.api.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0].target, "/rest/api/3/myself");
    Ok(())
}

/// Recoverable failures: an upstream 404 is never a successful JSON value.
/// The BashKit wrapper exits nonzero (`set -e` aborts on the failed inner
/// call) and the Monty wrapper surfaces the inner `RuntimeError`; both stay
/// recoverable tool errors.
#[tokio::test(flavor = "multi_thread")]
async fn shipped_wrappers_surface_recoverable_failures() -> Result<()> {
    let api = MockApi::spawn().await?;
    api.fail_all();
    let fixture = start_openapi_fixture(None, api).await?;

    let me = eval_one(&fixture.ctx, "jira_me", json!({})).await;
    assert!(
        is_error(&me),
        "a 404 upstream is a tool error, not JSON: {me}"
    );
    let me_text = display_text(&me);
    assert!(
        me_text.contains("jira_getCurrentUser") && me_text.contains("404"),
        "the failed inner call and upstream status must be visible: {me_text}"
    );

    let summary = eval_one(
        &fixture.ctx,
        "jira_issue_summary",
        json!({"issue": "PROJ-1"}),
    )
    .await;
    assert!(
        is_error(&summary),
        "a 404 upstream is a tool error: {summary}"
    );
    let summary_text = display_text(&summary);
    assert!(
        summary_text.contains("RuntimeError") && summary_text.contains("jira_getIssue"),
        "the uncaught Monty RuntimeError must be visible: {summary_text}"
    );
    assert!(
        summary_text.contains("404"),
        "the upstream status must be visible: {summary_text}"
    );

    let requests = fixture.api.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    Ok(())
}

/// Package-qualified view: installed under package `jira-openapi`, the same
/// shipped wrapper files still bind (the same-package view is bare
/// `<server>_<raw>`), while every other consumer view sees the qualified
/// `jira-openapi__jira_<raw>` name — the qualification wrapper selectors
/// must never silently rename or break.
#[tokio::test(flavor = "multi_thread")]
async fn shipped_wrappers_bind_across_package_qualified_views() -> Result<()> {
    let api = MockApi::spawn().await?;
    let fixture = start_openapi_fixture(Some(PACKAGE), api).await?;

    let registration = &fixture.registration;
    assert_eq!(registration.server, "jira");
    assert_eq!(registration.package.as_deref(), Some(PACKAGE));

    // Same-package consumer view: bare names, the shipped selectors bind.
    let declarations = nats_declarations(&fixture.config);
    assert_eq!(declarations.len(), CATALOG_SIZE);
    assert!(
        declarations.iter().any(|d| d.name == "jira_getCurrentUser"),
        "the same-package view must stay bare"
    );
    let me = eval_one(&fixture.ctx, "jira_me", json!({})).await;
    assert!(!is_error(&me), "same-package wrappers must still run: {me}");
    assert_eq!(
        display_text(&me).trim(),
        "Jira Service Account <svc@example.com>",
        "the package-bound wrapper must use Cloud displayName: {me}"
    );

    // Cross-view consistency: the same registration qualified for every
    // other consumer, within the 64-character limit, and the qualified name
    // resolves back to the same package/server/operation.
    let qualified = ServerIdentity::agent_visible_name(None, registration, "getCurrentUser");
    assert_eq!(qualified, "jira-openapi__jira_getCurrentUser");
    assert!(qualified.len() <= 64, "qualified name must fit the limit");
    let top_level_view =
        ServerIdentity::agent_visible_name(Some("other-package"), registration, "getCurrentUser");
    assert_eq!(
        top_level_view, qualified,
        "every non-same-package view qualifies identically"
    );
    let resolved =
        ServerIdentity::parse_agent_tool_name(&qualified, std::slice::from_ref(registration), None)
            .expect("the qualified name must resolve back to the registration");
    assert_eq!(
        resolved.0,
        server_identity_token(
            registration.package.as_deref(),
            registration.config.as_str(),
            registration.server.as_str()
        ),
        "the identity the name resolves to must be the registration's own"
    );
    assert_eq!(resolved.1, "getCurrentUser", "raw tool name");
    Ok(())
}
