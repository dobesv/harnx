use rmcp::handler::server::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData,
    InitializeRequestParams, ListPromptsResult, ListResourcesResult, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig,
};
use rmcp::service::{RequestContext, RoleServer, ServiceError};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::cli::Cli;
use crate::message_patches::{MessagePatchError, MessagePatches};
use stdio_bound::{finish_result, ResultLimits};
use upstream_errors::proxy_error;
pub(crate) use upstream_errors::{
    oauth_connect_error_text, oauth_proxy_error, safe_tool_error, SAFE_UPSTREAM_FAILURE,
};
use upstream_session::{CurrentSession, UpstreamSession};

mod connect;
mod connect_errors;
mod stdio_bound;
mod upstream_errors;
mod upstream_session;

/// Log a failed message patch: flag, stage and failure kind only. The tool
/// name is left out because the client chose it and nothing has checked it.
fn log_patch_failure(message: &str) {
    log::warn!("remote MCP proxy: {message}");
}

/// Tool error for a failed message patch, also logged.
fn patch_failure(context: &str, error: MessagePatchError) -> CallToolResult {
    let message = format!("{context}: {error}");
    log_patch_failure(&message);
    CallToolResult::error(vec![ContentBlock::text(message)])
}

/// Metric label for a call the call patch rejected before it reached the
/// upstream. The requested name is client-chosen and was never checked
/// against anything, so it would be an unbounded label; this matches the
/// label other harnx servers give tools they don't know.
const REJECTED_CALL_METRIC_TOOL: &str = "unknown";

/// A call the call patch rejected. It never reached the upstream, so it is
/// counted under [`REJECTED_CALL_METRIC_TOOL`], not the requested name.
fn rejected_call(started: Instant, error: MessagePatchError) -> CallToolResult {
    harnx_metrics::record_tool_call(REJECTED_CALL_METRIC_TOOL, false, started.elapsed());
    patch_failure("tool call not sent", error)
}

fn tool_call_succeeded(result: &Result<CallToolResult, ErrorData>) -> bool {
    result
        .as_ref()
        .is_ok_and(|result| result.is_error != Some(true))
}

pub struct RemoteProxyServer {
    cli: Cli,
    patches: MessagePatches,
    limits: ResultLimits,
    /// Held for a whole connection attempt, so only one runs at a time.
    connecting: Mutex<()>,
    session: CurrentSession,
    shutdown: CancellationToken,
}

impl RemoteProxyServer {
    /// Compiles the message patch flags; an invalid expression fails here,
    /// before any upstream connection is attempted.
    pub fn new(cli: Cli) -> Result<Self, harnx_jaq_patch::PipelineCompileError> {
        Ok(Self {
            patches: MessagePatches::from_flags(&cli)?,
            limits: ResultLimits::from_policies(cli.output.policies()),
            cli,
            connecting: Mutex::new(()),
            session: CurrentSession::default(),
            shutdown: CancellationToken::new(),
        })
    }

    /// Whether client-credentials proxy mode is selected. This mode changes
    /// only the boundaries: the connect branch picks the auth adapter, and all
    /// untrusted upstream text is replaced with safe diagnostics.
    fn client_credentials_mode(&self) -> bool {
        self.cli.oauth_token_url.is_some()
    }

    /// Error for a request that failed on `session`, which is dropped if the
    /// failure shows it is gone. The request is not retried: the upstream may
    /// already have run it.
    fn request_error(&self, session: &Arc<UpstreamSession>, err: ServiceError) -> ErrorData {
        self.session.note_failure(session, &err);
        self.proxy_error(err)
    }

    /// Error mapping for this server's mode.
    fn proxy_error(&self, err: rmcp::service::ServiceError) -> ErrorData {
        if self.client_credentials_mode() {
            oauth_proxy_error(err)
        } else {
            proxy_error(err)
        }
    }

    pub async fn shutdown_remote(&self) -> Result<(), tokio::task::JoinError> {
        // Wake the connecting caller before waiting for its lock. A stalled
        // upstream handshake must not block shutdown or permit a later reconnect.
        self.shutdown.cancel();
        // Only wait out a running attempt. Holding the lock while the session
        // closes would hang new requests instead of failing them.
        drop(self.connecting.lock().await);
        match self.session.take() {
            Some(session) => session.close().await,
            None => Ok(()),
        }
    }
}

impl ServerHandler for RemoteProxyServer {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_prompts()
                .enable_resources()
                .build(),
        );
        info.server_info =
            rmcp::model::Implementation::new("harnx-mcp-remote", env!("CARGO_PKG_VERSION"));
        info
    }

    async fn initialize(
        &self,
        _request: InitializeRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<rmcp::model::InitializeResult, ErrorData> {
        let session = self.ensure_connected().await?;
        // Forward what the remote negotiated, but answer under this proxy's own
        // identity. `peer_info` reports the identity as optional because a
        // discovery response need not carry one; it is dropped either way, so
        // only the negotiated fields are copied across.
        let mut info = self.get_info();
        if let Some(peer_info) = session.peer().peer_info() {
            info.protocol_version = peer_info.protocol_version.clone();
            info.capabilities = peer_info.capabilities.clone();
            info.instructions = peer_info.instructions.clone();
            info.meta = peer_info.meta.clone();
        }
        info.server_info =
            rmcp::model::Implementation::new("harnx-mcp-remote", env!("CARGO_PKG_VERSION"));
        Ok(info)
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let session = self.ensure_connected().await?;
        let page = session
            .peer()
            .list_tools(request)
            .await
            .map_err(|err| self.request_error(&session, err))?;
        // Each page is patched on its own and forwarded with its patched
        // cursor; the client drives pagination.
        self.patches.tools_list(page).map_err(|error| {
            let message = format!("tools/list page rejected: {error}");
            log_patch_failure(&message);
            ErrorData::internal_error(error.to_string(), None)
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.dispatch_call_tool(request, _context)
            .await
            .map(Into::into)
    }

    async fn list_prompts(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        let session = self.ensure_connected().await?;
        session
            .peer()
            .list_prompts(request)
            .await
            .map_err(|err| self.request_error(&session, err))
    }

    async fn list_resources(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        let session = self.ensure_connected().await?;
        session
            .peer()
            .list_resources(request)
            .await
            .map_err(|err| self.request_error(&session, err))
    }
}

impl RemoteProxyServer {
    /// The tool dispatch, which always finishes in a single step.
    ///
    /// `call_tool` must return `CallToolResponse`, whose other variants cover
    /// elicitation and long-running tasks that this server does not use.
    /// Dispatching separately keeps every arm returning a plain
    /// `CallToolResult`.
    ///
    /// Error handling follows SEP-1303 and MCP specification: remote domain errors (including `CallToolResult`
    /// with `is_error: Some(true)`) pass through as `Ok(CallToolResult)`. Only transport
    /// and lifecycle failures (connection and service errors) become `Err(ErrorData)`
    /// JSON-RPC error frames.
    async fn dispatch_call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let tool_name = request.name.clone();
        let started = Instant::now();
        let request = match self.patches.tool_call(request) {
            Ok(request) => request,
            Err(error) => return Ok(rejected_call(started, error)),
        };
        // A call that can't connect fails like one the upstream drops, so the
        // metric below counts both.
        let result = match self.ensure_connected().await {
            Ok(session) => self.call_upstream(&session, request).await,
            Err(error) => Err(error),
        };
        let result = finish_result(&self.patches, &self.limits, &tool_name, result).await;
        // mcp-remote is stdio-only; without a cached list, labels follow the upstream tool namespace.
        harnx_metrics::record_tool_call(
            &tool_name,
            tool_call_succeeded(&result),
            started.elapsed(),
        );
        result
    }

    async fn call_upstream(
        &self,
        session: &Arc<UpstreamSession>,
        request: CallToolRequestParams,
    ) -> Result<CallToolResult, ErrorData> {
        // `call_tool` returns `Result<CallToolResult, ServiceError>`. The Ok path
        // includes remote CallToolResults where `is_error==true`, which correctly
        // propagates to callers. The Err path (transport/lifecycle failures) is mapped
        // to ErrorData via request_error.
        let result = session
            .peer()
            .call_tool(request)
            .await
            .map_err(|err| self.request_error(session, err));
        // Client-credentials mode: a failed tool result is an Ok service
        // response whose content is untrusted upstream text — it can echo the
        // presented token, including one retired mid-flight by a rotation.
        // The failure flag and envelope survive; the content does not.
        // The result patch runs on what this returns, so this decision keys
        // on the upstream's original `isError`.
        match result {
            Ok(upstream) if self.client_credentials_mode() && upstream.is_error == Some(true) => {
                Ok(safe_tool_error())
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod reconnect_tests;

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use clap::Parser;
    use rmcp::model::ErrorData;
    use rmcp::service::{
        ClientInitializeError, ClientLifecycleMode, RoleClient, RxJsonRpcMessage, ServiceError,
        TxJsonRpcMessage,
    };
    use rmcp::transport::Transport;
    use rmcp::transport::{streamable_http_client::StreamableHttpError, DynamicTransportError};
    use rmcp::ServiceExt;
    use tokio::io::AsyncReadExt;
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::oneshot;
    use tokio::time::timeout;

    use super::*;
    use crate::authenticated_http::SafeHttpError;
    use crate::client_handler::RemoteClientHandler;

    /// Wraps a transport error the way rmcp's service worker does, so the
    /// OAuth mappers can be audited against the real chain types.
    fn transport_send<E: std::error::Error + Send + Sync + 'static>(error: E) -> ServiceError {
        ServiceError::TransportSend(DynamicTransportError::from_parts(
            "test-transport",
            std::any::TypeId::of::<()>(),
            Box::new(error),
        ))
    }

    /// B1: rmcp builds `ReinitializationFailed` after a session-recovery
    /// re-initialization whose answer is an upstream JSON-RPC error. Its
    /// Display embeds the upstream message and data, so it must fall back
    /// to the static text — while the adapter's own `SafeHttpError`
    /// diagnostics keep flowing through.
    #[test]
    fn oauth_transport_error_whitelist_fails_closed_on_untrusted_variants() {
        let sentinels = ["reinit-msg-sentinel-4101", "reinit-data-sentinel-4102"];
        let reinit = transport_send(
            StreamableHttpError::<SafeHttpError>::ReinitializationFailed(
                ErrorData::internal_error(
                    format!("rejected {}", sentinels[0]),
                    Some(serde_json::json!({ "echo": sentinels[1] })),
                ),
            ),
        );
        let frame = oauth_proxy_error(reinit);
        assert_eq!(frame.message, SAFE_UPSTREAM_FAILURE);
        for sentinel in sentinels {
            assert!(!frame.message.contains(sentinel), "{}", frame.message);
        }

        // A body preview kept by rmcp's response parsing is upstream text too.
        let preview = transport_send(
            StreamableHttpError::<SafeHttpError>::UnexpectedServerResponse(
                format!("HTTP 200 OK: {}", sentinels[0]).into(),
            ),
        );
        assert_eq!(oauth_proxy_error(preview).message, SAFE_UPSTREAM_FAILURE);

        // Attacker-controlled header values stay behind the fallback.
        let content_type = transport_send(
            StreamableHttpError::<SafeHttpError>::UnexpectedContentType(Some(sentinels[0].into())),
        );
        assert_eq!(
            oauth_proxy_error(content_type).message,
            SAFE_UPSTREAM_FAILURE
        );
    }

    /// The adapter's positively identified safe diagnostics — the provider's
    /// status-bearing token errors and rmcp's own static labels — keep
    /// flowing; removing the whitelist would break these assertions.
    #[test]
    fn oauth_transport_error_whitelist_keeps_safe_diagnostics() {
        let refresh = transport_send(StreamableHttpError::<SafeHttpError>::Client(SafeHttpError(
            "client-credentials token refresh failed (token endpoint returned HTTP 500)"
                .to_string(),
        )));
        assert!(oauth_proxy_error(refresh)
            .message
            .contains("client-credentials token refresh failed"));

        let expired = transport_send(StreamableHttpError::<SafeHttpError>::SessionExpired);
        assert!(oauth_proxy_error(expired)
            .message
            .contains("Session expired (HTTP 404)"));
    }

    /// B9: a decoded JSON-RPC error answering the initial authenticated
    /// initialize reaches the connect path's non-transport fallback, as do
    /// the Debug-printing message/result variants. Identified adapter
    /// diagnostics and local `ConnectionClosed` labels keep their text.
    #[test]
    fn oauth_connect_error_text_uses_static_fallback_for_decoded_errors() {
        let json_rpc = ClientInitializeError::JsonRpcError(ErrorData::internal_error(
            "init-msg-sentinel-4101 echoed bearer access-token-1",
            Some(serde_json::json!({ "echo": "init-data-sentinel-4102" })),
        ));
        let rendered = oauth_connect_error_text(&json_rpc);
        assert_eq!(rendered, SAFE_UPSTREAM_FAILURE);
        assert!(!rendered.contains("sentinel"));

        let transport = ClientInitializeError::TransportError {
            error: DynamicTransportError::from_parts(
                "test-transport",
                std::any::TypeId::of::<()>(),
                Box::new(StreamableHttpError::<SafeHttpError>::Client(SafeHttpError(
                    "client-credentials token refresh failed".to_string(),
                ))),
            ),
            context: "sending initialize".into(),
        };
        assert!(oauth_connect_error_text(&transport)
            .contains("client-credentials token refresh failed"));

        // An unidentified transport chain falls back instead of echoing it.
        let unknown = ClientInitializeError::TransportError {
            error: DynamicTransportError::from_parts(
                "test-transport",
                std::any::TypeId::of::<()>(),
                Box::new(
                    StreamableHttpError::<SafeHttpError>::ReinitializationFailed(
                        ErrorData::internal_error("init-msg-sentinel-4101", None),
                    ),
                ),
            ),
            context: "sending initialize".into(),
        };
        assert_eq!(
            oauth_connect_error_text(&unknown),
            SAFE_UPSTREAM_FAILURE,
            "unknown chains must not render their Display"
        );
    }

    pub(super) fn proxy_for_listener(listener: &TcpListener) -> Arc<RemoteProxyServer> {
        proxy_for_url(&format!("http://{}/mcp", listener.local_addr().unwrap()))
    }

    pub(super) fn proxy_for_url(url: &str) -> Arc<RemoteProxyServer> {
        Arc::new(
            RemoteProxyServer::new(Cli::parse_from(["harnx-mcp-remote", "--url", url]))
                .expect("no patch flags"),
        )
    }

    pub(super) async fn accept_stalled_handshake(listener: &TcpListener) -> TcpStream {
        let (mut stream, _) = timeout(Duration::from_secs(5), listener.accept())
            .await
            .expect("upstream connection should start")
            .expect("accept upstream connection");
        let mut buffer = [0; 1024];
        let read = timeout(Duration::from_secs(5), stream.read(&mut buffer))
            .await
            .expect("upstream handshake should start")
            .expect("read upstream handshake");
        assert!(read > 0, "proxy should send an upstream HTTP request");
        stream
    }

    #[tokio::test]
    async fn shutdown_cancels_stalled_lazy_handshake() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = proxy_for_listener(&listener);
        let (client_io, server_io) = tokio::io::duplex(4096);
        let downstream = tokio::spawn({
            let proxy = proxy.clone();
            async move { proxy.serve(server_io).await.unwrap() }
        });
        let client = rmcp::service::serve_client_with_lifecycle(
            (),
            client_io,
            ClientLifecycleMode::Auto {
                preferred_versions: vec![rmcp::model::ProtocolVersion::V_2026_07_28],
                legacy_version: None,
            },
        )
        .await
        .unwrap();
        let request = tokio::spawn({
            let peer = client.peer().clone();
            async move { peer.list_tools(None).await }
        });
        // Keep this socket open and unanswered until shutdown has completed.
        let _stalled = accept_stalled_handshake(&listener).await;
        // rmcp's serve future returns only after the first non-discover request.
        let downstream = timeout(Duration::from_secs(5), downstream)
            .await
            .unwrap()
            .unwrap();
        timeout(Duration::from_secs(5), proxy.shutdown_remote())
            .await
            .expect("shutdown must not wait for upstream handshake")
            .unwrap();
        let error = timeout(Duration::from_secs(5), request)
            .await
            .unwrap()
            .unwrap()
            .expect_err("in-flight request must fail on shutdown");
        assert!(error.to_string().contains("shut down"), "{error}");
        assert!(proxy.session.live().is_none());
        assert!(proxy
            .ensure_connected()
            .await
            .err()
            .unwrap()
            .message
            .contains("shut down"));
        client.cancel().await.unwrap();
        downstream.cancel().await.unwrap();
    }

    #[tokio::test]
    async fn cancelled_lazy_connect_can_retry() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = proxy_for_listener(&listener);
        let connect = tokio::spawn({
            let proxy = proxy.clone();
            async move { proxy.ensure_connected().await }
        });
        let _stalled = accept_stalled_handshake(&listener).await;
        connect.abort();
        assert!(connect.await.err().unwrap().is_cancelled());
        assert!(proxy.session.live().is_none());
        let retry = tokio::spawn({
            let proxy = proxy.clone();
            async move { proxy.ensure_connected().await }
        });
        let _second_handshake = accept_stalled_handshake(&listener).await;
        timeout(Duration::from_secs(5), proxy.shutdown_remote())
            .await
            .unwrap()
            .unwrap();
        assert!(retry.await.unwrap().is_err());
    }

    struct ControlledCloseTransport {
        closing: Option<oneshot::Sender<()>>,
        release: oneshot::Receiver<()>,
    }

    impl Transport<RoleClient> for ControlledCloseTransport {
        type Error = std::io::Error;

        fn send(
            &mut self,
            _item: TxJsonRpcMessage<RoleClient>,
        ) -> impl std::future::Future<Output = Result<(), Self::Error>> + Send + 'static {
            std::future::ready(Ok(()))
        }

        async fn receive(&mut self) -> Option<RxJsonRpcMessage<RoleClient>> {
            std::future::pending().await
        }

        async fn close(&mut self) -> Result<(), Self::Error> {
            self.closing.take().unwrap().send(()).unwrap();
            (&mut self.release).await.unwrap();
            Ok(())
        }
    }

    #[tokio::test]
    async fn shutdown_awaits_established_upstream_cancellation() {
        let proxy = proxy_for_url("http://127.0.0.1:1/mcp");
        let (closing_tx, closing_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let service = rmcp::service::serve_directly(
            RemoteClientHandler,
            ControlledCloseTransport {
                closing: Some(closing_tx),
                release: release_rx,
            },
            None,
        );
        let peer = service.peer().clone();
        proxy.session.set(UpstreamSession::new(service));
        let shutdown = tokio::spawn({
            let proxy = proxy.clone();
            async move { proxy.shutdown_remote().await }
        });
        timeout(Duration::from_secs(5), closing_rx)
            .await
            .unwrap()
            .unwrap();
        assert!(
            !shutdown.is_finished(),
            "shutdown must await transport cleanup"
        );
        assert!(proxy
            .ensure_connected()
            .await
            .err()
            .unwrap()
            .message
            .contains("shut down"));
        release_tx.send(()).unwrap();
        timeout(Duration::from_secs(5), shutdown)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(peer.is_transport_closed());
        assert!(proxy.session.live().is_none());
        proxy.shutdown_remote().await.unwrap();
    }

    /// B2: the upstream closes the connection while a request is waiting.
    /// The request fails, and the next one starts a new handshake.
    #[tokio::test]
    async fn closed_upstream_transport_is_replaced_on_the_next_request() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = proxy_for_listener(&listener);
        let (client_io, upstream_io) = tokio::io::duplex(4096);
        let service = rmcp::service::serve_directly(RemoteClientHandler, client_io, None);
        proxy.session.set(UpstreamSession::new(service));
        let session = proxy.ensure_connected().await.ok().unwrap();
        drop(upstream_io);
        let error = timeout(Duration::from_secs(5), session.peer().list_tools(None))
            .await
            .unwrap()
            .expect_err("the upstream closed the connection");
        proxy.request_error(&session, error);

        let next = tokio::spawn({
            let proxy = proxy.clone();
            async move { proxy.ensure_connected().await }
        });
        let _handshake = accept_stalled_handshake(&listener).await;
        timeout(Duration::from_secs(5), proxy.shutdown_remote())
            .await
            .unwrap()
            .unwrap();
        assert!(next.await.unwrap().is_err());
    }

    /// A rejected call's requested name is client-chosen and unchecked; the
    /// metric labels it with the fixed value so it can't grow cardinality.
    #[test]
    fn rejected_call_metric_uses_the_fixed_tool_label() {
        use metrics_util::debugging::DebuggingRecorder;

        let cli = Cli::parse_from([
            "harnx-mcp-remote",
            "--url",
            "http://127.0.0.1:1/mcp",
            "--tool-call-patch",
            "error(\"no\")",
        ]);
        let patches = crate::message_patches::MessagePatches::from_flags(&cli).expect("compile");
        let client_name = "client-chosen-name-5521";
        let error = patches
            .tool_call(CallToolRequestParams::new(client_name))
            .expect_err("the patch rejects every call");

        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let result =
            metrics::with_local_recorder(&recorder, || rejected_call(Instant::now(), error));
        assert_eq!(result.is_error, Some(true));

        let snapshot = snapshotter.snapshot().into_vec();
        let counted_as_error = snapshot.iter().any(|(key, ..)| {
            key.key().name() == harnx_metrics::TOOL_CALLS_TOTAL
                && key
                    .key()
                    .labels()
                    .any(|label| label.key() == "status" && label.value() == "error")
        });
        assert!(counted_as_error, "the rejected call is counted as an error");
        for (key, ..) in snapshot {
            let labels: Vec<_> = key
                .key()
                .labels()
                .filter(|label| label.key() == "tool")
                .map(|label| label.value().to_owned())
                .collect();
            assert_eq!(labels, [REJECTED_CALL_METRIC_TOOL], "{key:?}");
        }
    }
}
