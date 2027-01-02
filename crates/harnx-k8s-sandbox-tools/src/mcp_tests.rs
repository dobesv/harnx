use super::*;
use anyhow::Result;
use metrics_util::debugging::{DebugValue, DebuggingRecorder};
use rmcp::handler::server::{router::tool::ToolRouter, wrapper::Parameters};
use rmcp::model::{ContentBlock, ErrorData, ServerCapabilities, ServerConfig};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{tool, tool_handler, tool_router, ServerHandler};
use std::sync::atomic::{AtomicUsize, Ordering};

#[path = "mcp_tests/shared_cancellation.rs"]
mod shared_cancellation;

#[derive(Debug, serde::Deserialize, rmcp::schemars::JsonSchema)]
struct CounterArgs {}

#[derive(Clone)]
struct CounterServer {
    calls: Arc<AtomicUsize>,
    started: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    tool_router: ToolRouter<Self>,
}

impl CounterServer {
    fn new(started: Arc<tokio::sync::Notify>, release: Arc<tokio::sync::Notify>) -> Self {
        Self {
            started,
            release,
            calls: Arc::new(AtomicUsize::new(0)),
            tool_router: Self::tool_router(),
        }
    }
}

#[tool_router]
impl CounterServer {
    #[tool(description = "Increment this MCP session's counter")]
    fn increment(
        &self,
        Parameters(CounterArgs {}): Parameters<CounterArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let count = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(CallToolResult::success(vec![ContentBlock::text(
            count.to_string(),
        )]))
    }

    #[tool(description = "Return an MCP tool error result")]
    fn error_result(
        &self,
        Parameters(CounterArgs {}): Parameters<CounterArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        Ok(CallToolResult::error(vec![ContentBlock::text(
            "recoverable tool failure",
        )]))
    }

    #[tool(description = "Return an MCP protocol error")]
    fn protocol_error(
        &self,
        Parameters(CounterArgs {}): Parameters<CounterArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        Err(ErrorData::internal_error("protocol tool failure", None))
    }

    #[tool(description = "Wait until the request is cancelled")]
    async fn blocking(
        &self,
        Parameters(CounterArgs {}): Parameters<CounterArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.started.notify_one();
        std::future::pending().await
    }

    #[tool(description = "Complete after pre-dispatch deadline")]
    async fn slow_success(
        &self,
        Parameters(CounterArgs {}): Parameters<CounterArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        self.started.notify_one();
        self.release.notified().await;
        let count = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(CallToolResult::success(vec![ContentBlock::text(
            count.to_string(),
        )]))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for CounterServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
}

fn response_text(value: &Value) -> &str {
    value["content"][0]["text"].as_str().unwrap()
}

struct TestMcp {
    started: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    caller: StreamableHttpMcpCaller,
    endpoint: String,
    shutdown: CancellationToken,
    server: tokio::task::JoinHandle<()>,
}

impl TestMcp {
    async fn start() -> Result<Self> {
        Self::start_with_config(McpCallerConfig::default()).await
    }

    async fn start_with_config(config: McpCallerConfig) -> Result<Self> {
        let shutdown = CancellationToken::new();
        let started = Arc::new(tokio::sync::Notify::new());
        let server_started = started.clone();
        let release = Arc::new(tokio::sync::Notify::new());
        let server_release = release.clone();
        let service: StreamableHttpService<CounterServer, LocalSessionManager> =
            StreamableHttpService::new(
                move || {
                    Ok(CounterServer::new(
                        server_started.clone(),
                        server_release.clone(),
                    ))
                },
                Default::default(),
                StreamableHttpServerConfig::default()
                    .with_json_response(true)
                    .with_cancellation_token(shutdown.child_token())
                    .disable_allowed_hosts(),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}/mcp", listener.local_addr()?);
        let server_shutdown = shutdown.clone();
        let server = tokio::spawn(async move {
            axum::serve(listener, axum::Router::new().nest_service("/mcp", service))
                .with_graceful_shutdown(async move { server_shutdown.cancelled().await })
                .await
                .unwrap();
        });
        Ok(Self {
            started,
            release,
            caller: StreamableHttpMcpCaller::with_config(config)?,
            endpoint,
            shutdown,
            server,
        })
    }

    async fn call(
        &self,
        sandbox_id: &str,
        tool: &str,
        cancel: CancellationToken,
    ) -> Result<Value, McpCallError> {
        self.caller
            .call(
                sandbox_id,
                &self.endpoint,
                tool,
                Map::new(),
                BTreeSet::new(),
                cancel,
            )
            .await
    }

    async fn increment(&self, sandbox_id: &str) -> Result<Value, McpCallError> {
        self.call(sandbox_id, "increment", CancellationToken::new())
            .await
    }

    async fn stop(self) -> Result<()> {
        self.shutdown.cancel();
        self.server.await?;
        Ok(())
    }
}

#[tokio::test]
async fn caller_reuses_one_stateful_mcp_session_per_sandbox() -> Result<()> {
    harnx_core::require_nextest();
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    metrics::set_global_recorder(recorder).expect("test process has no metrics recorder");
    let mcp = TestMcp::start().await?;

    assert_eq!(response_text(&mcp.increment("sandbox-a").await?), "1");
    assert_eq!(response_text(&mcp.increment("sandbox-a").await?), "2");
    assert_eq!(response_text(&mcp.increment("sandbox-b").await?), "1");

    let recoverable = mcp
        .call("sandbox-a", "error_result", CancellationToken::new())
        .await?;
    assert_eq!(recoverable["isError"], true);
    assert_eq!(
        recoverable["content"][0]["text"],
        "recoverable tool failure"
    );
    let sandbox_error_metrics = snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .filter(|(key, _, _, value)| {
            key.key().name() == "harnx_sandbox_gateway_operation_total"
                && key
                    .key()
                    .labels()
                    .any(|label| label.key() == "outcome" && label.value() == "sandbox_error")
                && *value == DebugValue::Counter(1)
        })
        .count();
    assert_eq!(sandbox_error_metrics, 1);

    let error = mcp
        .call("sandbox-a", "protocol_error", CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error.kind, McpCallErrorKind::Call);
    assert!(error.message.contains("protocol tool failure"));
    // A protocol failure invalidates the session, so the replacement gets
    // a fresh process registry rather than reusing uncertain state.
    assert_eq!(response_text(&mcp.increment("sandbox-a").await?), "1");

    let cancel = CancellationToken::new();
    cancel.cancel();
    let error = mcp.call("sandbox-a", "blocking", cancel).await.unwrap_err();
    assert_eq!(error.kind, McpCallErrorKind::Cancelled);

    mcp.caller.disconnect("sandbox-a").await;
    assert_eq!(response_text(&mcp.increment("sandbox-a").await?), "1");

    mcp.stop().await?;
    Ok(())
}

/// An old pod answers a tool it doesn't have this way, while other calls are
/// running on the same connection.
#[tokio::test]
async fn refused_request_leaves_the_shared_session_to_other_calls() -> Result<()> {
    let mcp = TestMcp::start().await?;
    let running = mcp.call("shared", "slow_success", CancellationToken::new());
    let refused = async {
        mcp.started.notified().await;
        let error = mcp
            .call("shared", "read_bytes", CancellationToken::new())
            .await
            .unwrap_err();
        mcp.release.notify_one();
        error
    };
    let (running, error) = tokio::join!(running, refused);

    let source = std::error::Error::source(&error).and_then(|source| source.downcast_ref());
    assert!(
        matches!(source, Some(ServiceError::McpError(data)) if data.code == ErrorCode::INVALID_PARAMS),
        "{error:?}"
    );
    assert_eq!(response_text(&running?), "1");
    assert_eq!(response_text(&mcp.increment("shared").await?), "2");
    mcp.stop().await?;
    Ok(())
}

#[tokio::test]
async fn empty_session_slot_remains_reserved() {
    let slot = Arc::new(SessionSlot {
        current: Mutex::new(None),
    });

    assert!(retain_session_slot(&slot));
}

async fn unavailable_call(
    config: McpCallerConfig,
    sandbox_id: &str,
    tool: &str,
) -> Result<McpCallError> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}/mcp", listener.local_addr()?);
    drop(listener);
    let caller = StreamableHttpMcpCaller::with_config(config)?;
    Ok(caller
        .call(
            sandbox_id,
            &endpoint,
            tool,
            Map::new(),
            BTreeSet::new(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err())
}

#[tokio::test]
async fn caller_classifies_connection_establishment_failures() -> Result<()> {
    let error = unavailable_call(
        McpCallerConfig {
            max_attempts: 1,
            ..McpCallerConfig::default()
        },
        "sandbox-unavailable",
        "increment",
    )
    .await?;

    assert_eq!(error.kind, McpCallErrorKind::Connect);
    assert!(error.message.contains("connect to sandbox MCP"));
    Ok(())
}

#[tokio::test]
async fn already_cancelled_call_skips_connection_attempt() -> Result<()> {
    let caller = StreamableHttpMcpCaller::new()?;
    let cancel = CancellationToken::new();
    cancel.cancel();

    let error = caller
        .call(
            "cancelled",
            "http://127.0.0.1:1/mcp",
            "increment",
            Map::new(),
            BTreeSet::new(),
            cancel,
        )
        .await
        .unwrap_err();

    assert_eq!(error.kind, McpCallErrorKind::Cancelled);
    assert_eq!(error.attempts, 0);
    assert!(caller.sessions.lock().await.is_empty());
    Ok(())
}

#[tokio::test]
async fn connection_retry_exhaustion_reports_exact_attempt_count() -> Result<()> {
    let error = unavailable_call(
        McpCallerConfig {
            backoff_base: Duration::ZERO,
            backoff_cap: Duration::ZERO,
            max_attempts: 2,
            ..McpCallerConfig::default()
        },
        "retry-count",
        "increment",
    )
    .await?;

    assert_eq!(error.kind, McpCallErrorKind::Connect);
    assert_eq!(error.attempts, 2);
    assert!(error.message.contains("connect to sandbox MCP"));
    Ok(())
}

async fn spawn_counter_server(
    shutdown: CancellationToken,
) -> Result<(String, tokio::task::JoinHandle<()>)> {
    let started = Arc::new(tokio::sync::Notify::new());
    let service: StreamableHttpService<CounterServer, LocalSessionManager> =
        StreamableHttpService::new(
            move || {
                Ok(CounterServer::new(
                    started.clone(),
                    Arc::new(tokio::sync::Notify::new()),
                ))
            },
            Default::default(),
            StreamableHttpServerConfig::default()
                .with_json_response(true)
                .with_cancellation_token(shutdown.child_token())
                .disable_allowed_hosts(),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}/mcp", listener.local_addr()?);
    let server_shutdown = shutdown.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().nest_service("/mcp", service))
            .with_graceful_shutdown(async move { server_shutdown.cancelled().await })
            .await
            .unwrap();
    });
    Ok((endpoint, server))
}

#[tokio::test]
async fn interleaved_calls_to_two_endpoints_preserve_both_sessions() -> Result<()> {
    harnx_core::require_nextest();
    // Test that calling endpoint A then endpoint B for the same sandbox_id
    // does NOT cancel the session on endpoint A.
    let shutdown = CancellationToken::new();
    let (endpoint1, server1) = spawn_counter_server(shutdown.child_token()).await?;
    let (endpoint2, server2) = spawn_counter_server(shutdown.child_token()).await?;

    let caller = StreamableHttpMcpCaller::new()?;

    // Call endpoint1 first
    let result1 = caller
        .call(
            "sandbox-shared",
            &endpoint1,
            "increment",
            Map::new(),
            BTreeSet::new(),
            CancellationToken::new(),
        )
        .await?;
    assert_eq!(response_text(&result1), "1");

    // Call endpoint2 - this should NOT cancel endpoint1's session
    let result2 = caller
        .call(
            "sandbox-shared",
            &endpoint2,
            "increment",
            Map::new(),
            BTreeSet::new(),
            CancellationToken::new(),
        )
        .await?;
    assert_eq!(response_text(&result2), "1");

    // Call endpoint1 again - should reuse session (counter still 1, increments to 2)
    let result1_again = caller
        .call(
            "sandbox-shared",
            &endpoint1,
            "increment",
            Map::new(),
            BTreeSet::new(),
            CancellationToken::new(),
        )
        .await?;
    assert_eq!(
        response_text(&result1_again),
        "2",
        "endpoint1 session should still be alive after endpoint2 call"
    );

    // Verify both sessions are in the pool
    let sessions = caller.sessions.lock().await;
    assert_eq!(sessions.len(), 2, "should have two sessions in pool");
    assert!(sessions.contains_key(&("sandbox-shared".to_string(), endpoint1.clone())));
    assert!(sessions.contains_key(&("sandbox-shared".to_string(), endpoint2.clone())));

    shutdown.cancel();
    server1.await?;
    server2.await?;
    Ok(())
}

#[test]
fn call_request_marks_each_requested_capability_in_meta() {
    let capabilities = BTreeSet::from([harnx_toolset::CAPABILITY_STRUCTURED_RESULT.to_string()]);
    let request = call_request("exec", Map::new(), &capabilities);
    let meta = request.meta.expect("request _meta");
    assert_eq!(
        meta.get(harnx_toolset::CAPABILITY_STRUCTURED_RESULT),
        Some(&Value::Bool(true))
    );
    assert!(meta
        .get(harnx_core::execution_context::EXECUTION_CONTEXT_NAMESPACE)
        .is_none());

    let request = call_request("exec", Map::new(), &BTreeSet::new());
    assert!(request.meta.is_none());
}
