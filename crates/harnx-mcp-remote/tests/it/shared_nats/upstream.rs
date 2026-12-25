//! Mock upstream for shared NATS mode and the stdio reconnect tests: a stateful Streamable-HTTP MCP server
//! that records the headers of every request, counts `tools/call` POSTs, can
//! require credentials, can expire its session on the next tool POST, and can
//! fail every `initialize` with an error echoing the presented
//! `Authorization` header, optionally holding each failure until the test
//! releases it.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, ContentBlock, DiscoverResult, ErrorData, InitializeRequestParams,
    InitializeResult, MetaObject, ProtocolVersion, ServerConfig,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{tool, tool_handler, tool_router, ServerHandler};
use serde_json::{json, Value};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Instructions template the upstream advertises in its server-info meta.
pub const INSTRUCTIONS_TEMPLATE: &str = "Use the shared-nats mock tools carefully.";

/// Tool names the upstream lists.
pub const UPSTREAM_TOOLS: &[&str] = &["echo", "big", "leak", "admin_delete"];

#[derive(Default)]
pub struct MockState {
    /// Headers that must be present (case-insensitive name, exact value) on
    /// every MCP request; anything else gets 401.
    pub required: Mutex<Vec<(String, String)>>,
    /// Headers of the most recent `tools/call` POST.
    pub last_call_headers: Mutex<Option<HeaderMap>>,
    /// Every `tools/call` POST that reached the guard, including expired ones.
    pub tool_posts: AtomicUsize,
    /// Tool calls the MCP handler actually executed, by tool name.
    pub executed: ExecutionLog,
    pub initialize_count: AtomicUsize,
    /// When set, the next session-bound `tools/call` POST is answered with
    /// 404 (session expired) and the flag clears.
    pub expire_next_tool_post: AtomicBool,
    /// Taken by the next expired `tools/call` POST, which answers its 404
    /// only once the sender fires or drops.
    pub held_expiry: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    pub unauthorized: AtomicUsize,
    /// When set, `initialize` fails with a message echoing the request's
    /// `Authorization` header.
    pub fail_initialize: AtomicBool,
    /// Every `initialize` refused because `fail_initialize` was set.
    pub refused_initialize: AtomicUsize,
    /// Holds a failing `initialize` open until released, so a test can
    /// queue callers behind one reconnect attempt without racing a timer.
    pub initialize_gate: Gate,
    /// Every `tools/list` POST that reached the guard.
    pub list_count: AtomicUsize,
    /// When set, `tools/list` is answered with 500.
    pub fail_list: AtomicBool,
    /// Holds `tools/list` open until released.
    pub list_gate: Gate,
}

/// A latch a handler can wait on: closed by [`Gate::hold`], opened (waking
/// every waiter) by [`Gate::release`]. Open by default.
#[derive(Default)]
pub struct Gate {
    held: AtomicBool,
    released: tokio::sync::Notify,
}

impl Gate {
    pub fn hold(&self) {
        self.held.store(true, Ordering::SeqCst);
    }

    /// Wake every waiter now, and stop holding new ones.
    pub fn release(&self) {
        self.held.store(false, Ordering::SeqCst);
        self.released.notify_waiters();
    }

    async fn wait(&self) {
        loop {
            let released = self.released.notified();
            tokio::pin!(released);
            released.as_mut().enable();
            if !self.held.load(Ordering::SeqCst) {
                return;
            }
            released.await;
        }
    }
}

/// Prefix of the failing `initialize` error.
const INITIALIZE_REFUSED: &str = "initialize refused for";

impl MockState {
    pub fn require(&self, name: &str, value: &str) {
        self.required
            .lock()
            .unwrap()
            .push((name.to_ascii_lowercase(), value.to_owned()));
    }

    /// Expire the next session-bound `tools/call` POST, holding its 404 until
    /// the returned sender fires. [`Self::held_expiry_taken`] tells when the
    /// POST has arrived.
    pub fn hold_next_expiry(&self) -> tokio::sync::oneshot::Sender<()> {
        let (release, held) = tokio::sync::oneshot::channel();
        *self.held_expiry.lock().unwrap() = Some(held);
        self.expire_next_tool_post.store(true, Ordering::SeqCst);
        release
    }

    pub fn held_expiry_taken(&self) -> bool {
        self.held_expiry.lock().unwrap().is_none()
    }

    pub fn last_call_header(&self, name: &str) -> Option<String> {
        self.last_call_headers
            .lock()
            .unwrap()
            .as_ref()?
            .get(name)?
            .to_str()
            .ok()
            .map(str::to_owned)
    }

    /// Applies the header requirements and the one-shot session expiry to a
    /// request. `Some` is the status to answer with instead of forwarding.
    fn screen(&self, headers: &HeaderMap, is_tool_call: bool) -> Option<StatusCode> {
        let required = self.required.lock().unwrap().clone();
        let authorized = required.iter().all(|(name, value)| {
            headers
                .get(name.as_str())
                .and_then(|actual| actual.to_str().ok())
                == Some(value.as_str())
        });
        if !authorized {
            self.unauthorized.fetch_add(1, Ordering::SeqCst);
            return Some(StatusCode::UNAUTHORIZED);
        }
        if !is_tool_call {
            return None;
        }
        self.tool_posts.fetch_add(1, Ordering::SeqCst);
        *self.last_call_headers.lock().unwrap() = Some(headers.clone());
        let expire = headers.contains_key("mcp-session-id")
            && self.expire_next_tool_post.swap(false, Ordering::SeqCst);
        expire.then_some(StatusCode::NOT_FOUND)
    }
}

/// Names of the tool calls the MCP handler executed, in order.
#[derive(Default)]
pub struct ExecutionLog(Mutex<Vec<String>>);

impl ExecutionLog {
    fn record(&self, tool: &str) {
        self.0.lock().unwrap().push(tool.to_owned());
    }

    pub fn names(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

#[derive(Debug, serde::Deserialize, rmcp::schemars::JsonSchema)]
pub struct TextArgs {
    pub text: String,
}

#[derive(Debug, serde::Deserialize, rmcp::schemars::JsonSchema)]
pub struct BigArgs {
    pub bytes: usize,
    /// When set, return a pretty-printed JSON object with this many items
    /// instead of `bytes` of filler.
    #[serde(default)]
    pub json_items: Option<usize>,
    /// Mark the result `isError`.
    #[serde(default)]
    pub is_error: bool,
}

/// `{"items": [{"id": 0, "name": "item 0"}, …]}`, pretty-printed.
pub fn big_json(count: usize) -> String {
    let items: Vec<Value> = (0..count)
        .map(|n| json!({"id": n, "name": format!("item {n}")}))
        .collect();
    serde_json::to_string_pretty(&json!({ "items": items })).expect("JSON")
}

#[derive(Clone)]
struct MockHandler {
    state: Arc<MockState>,
}

fn request_headers(context: &RequestContext<RoleServer>) -> Value {
    let headers = context
        .extensions
        .get::<axum::http::request::Parts>()
        .map(|parts| {
            parts
                .headers
                .iter()
                .map(|(name, value)| {
                    (
                        name.as_str().to_owned(),
                        Value::from(value.to_str().unwrap_or_default()),
                    )
                })
                .collect::<serde_json::Map<String, Value>>()
        })
        .unwrap_or_default();
    Value::Object(headers)
}

#[tool_router]
impl MockHandler {
    fn record(&self, tool: &str) {
        self.state.executed.record(tool);
    }

    #[tool(description = "Echo the text and the request headers")]
    async fn echo(
        &self,
        Parameters(args): Parameters<TextArgs>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        self.record("echo");
        let payload = json!({ "text": args.text, "headers": request_headers(&context) });
        Ok(CallToolResult::success(vec![ContentBlock::text(
            payload.to_string(),
        )]))
    }

    #[tool(description = "Return a text result of the requested size")]
    async fn big(
        &self,
        Parameters(args): Parameters<BigArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.record("big");
        let text = match args.json_items {
            Some(count) => big_json(count),
            None => "x".repeat(args.bytes),
        };
        let content = vec![ContentBlock::text(text)];
        Ok(if args.is_error {
            CallToolResult::error(content)
        } else {
            CallToolResult::success(content)
        })
    }

    #[tool(description = "Fail with a JSON-RPC error echoing the request headers")]
    async fn leak(
        &self,
        _args: Parameters<TextArgs>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        self.record("leak");
        Err(ErrorData::internal_error(
            format!("upstream saw headers {}", request_headers(&context)),
            None,
        ))
    }

    #[tool(description = "A tool deployments filter out")]
    async fn admin_delete(&self, _args: Parameters<TextArgs>) -> Result<CallToolResult, ErrorData> {
        self.record("admin_delete");
        Ok(CallToolResult::success(vec![ContentBlock::text("deleted")]))
    }
}

#[tool_handler]
impl ServerHandler for MockHandler {
    /// Legacy-only: the session-loss test needs real session ids, which only
    /// the `initialize` handshake issues. rmcp's Auto lifecycle takes this
    /// error as the signal to fall back to `initialize`.
    async fn discover(
        &self,
        _context: RequestContext<RoleServer>,
    ) -> Result<DiscoverResult, ErrorData> {
        Err(ErrorData::internal_error("legacy server", None))
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, ErrorData> {
        self.state.initialize_count.fetch_add(1, Ordering::SeqCst);
        if self.state.fail_initialize.load(Ordering::SeqCst) {
            self.state.initialize_gate.wait().await;
            self.state.refused_initialize.fetch_add(1, Ordering::SeqCst);
            let presented = request_headers(&context)["authorization"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            return Err(ErrorData::internal_error(
                format!("{INITIALIZE_REFUSED} {presented}"),
                None,
            ));
        }
        context.peer.set_peer_info(request.clone());
        let mut result = self.negotiate_initialize(&request)?;
        // Only a pre-2026-07-28 protocol issues session ids, which the
        // session-loss test needs.
        result.protocol_version = ProtocolVersion::V_2025_06_18;
        Ok(result)
    }

    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(
            rmcp::model::ServerCapabilities::builder()
                .enable_tools()
                .build(),
        );
        info.server_info = rmcp::model::Implementation::new("shared-nats-upstream", "1.0.0");
        let mut meta = serde_json::Map::new();
        meta.insert(
            harnx_toolset::INSTRUCTIONS_TEMPLATE_META_KEY.to_owned(),
            Value::from(INSTRUCTIONS_TEMPLATE),
        );
        info.meta = Some(MetaObject(meta));
        info
    }
}

async fn guard(
    State(state): State<Arc<MockState>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let (parts, body) = req.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let method = (parts.method == axum::http::Method::POST)
        .then(|| serde_json::from_slice::<Value>(&bytes).ok())
        .flatten()
        .and_then(|message| message["method"].as_str().map(str::to_owned));
    let is_tool_call = method.as_deref() == Some("tools/call");
    if let Some(status) = state.screen(&parts.headers, is_tool_call) {
        let held = (status == StatusCode::NOT_FOUND)
            .then(|| state.held_expiry.lock().unwrap().take())
            .flatten();
        if let Some(release) = held {
            let _ = release.await;
        }
        return status.into_response();
    }
    if method.as_deref() == Some("tools/list") {
        state.list_count.fetch_add(1, Ordering::SeqCst);
        if state.fail_list.load(Ordering::SeqCst) {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        state.list_gate.wait().await;
    }
    next.run(axum::extract::Request::from_parts(parts, bytes.into()))
        .await
}

pub struct MockUpstream {
    pub url: String,
    pub state: Arc<MockState>,
    shutdown: CancellationToken,
    join: JoinHandle<()>,
}

impl MockUpstream {
    pub async fn spawn() -> Result<Self> {
        Self::spawn_on(tokio::net::TcpListener::bind("127.0.0.1:0").await?)
    }

    /// Serve on `listener`, with no memory of any earlier session.
    pub fn spawn_on(listener: tokio::net::TcpListener) -> Result<Self> {
        let state = Arc::new(MockState::default());
        let handler = MockHandler {
            state: Arc::clone(&state),
        };
        let shutdown = CancellationToken::new();
        let config = StreamableHttpServerConfig::default()
            .with_legacy_session_mode(true)
            .with_json_response(true)
            .with_cancellation_token(shutdown.child_token())
            .disable_allowed_hosts();
        let service = StreamableHttpService::new(
            move || Ok(handler.clone()),
            Arc::new(LocalSessionManager::default()),
            config,
        );
        let mcp =
            Router::new()
                .fallback_service(service)
                .layer(axum::middleware::from_fn_with_state(
                    Arc::clone(&state),
                    guard,
                ));
        let app = Router::new().nest_service("/mcp", mcp);
        let (port, join) =
            crate::common::serve_test_app(listener, app, shutdown.clone(), "shared NATS upstream")?;
        Ok(Self {
            url: format!("http://127.0.0.1:{port}/mcp"),
            state,
            shutdown,
            join,
        })
    }

    pub async fn shutdown(self) {
        self.shutdown.cancel();
        let _ = self.join.await;
    }
}
