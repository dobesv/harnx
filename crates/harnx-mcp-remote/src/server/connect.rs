//! Opening the stdio proxy's upstream connection: on the first request, and
//! again on the next request after it was lost.

use std::sync::Arc;
use std::time::Duration;

use rmcp::model::ErrorData;
use rmcp::service::{ClientInitializeError, RoleClient, RunningService};

use super::connect_errors::{build_error_text, handshake_error_text};
use super::upstream_session::UpstreamSession;
use super::{oauth_connect_error_text, RemoteProxyServer};
use crate::client_handler::RemoteClientHandler;
use crate::transport::{build_client_credentials_transport, build_transport, UpstreamTransport};

/// How long a request waits for a reconnect, including the wait for one
/// that is already running. As long as shared mode gives one startup
/// attempt, which lists the tools too.
pub(super) const RECONNECT_TIMEOUT: Duration = Duration::from_secs(10);

fn reconnect_timed_out() -> ErrorData {
    let seconds = RECONNECT_TIMEOUT.as_secs();
    ErrorData::internal_error(
        format!("failed to connect to remote MCP server: timed out after {seconds} seconds"),
        None,
    )
}

impl RemoteProxyServer {
    /// Discover-flow clients skip initialize, so every forwarded request uses
    /// this same single-flight connection path. Only successful attempts are
    /// kept, and a session that was lost since is replaced here.
    ///
    /// The first connection has no deadline: a stalled upstream holds the
    /// connection lock, blocking the first request and queueing the rest until
    /// `shutdown_remote` cancels the token. Reconnects get
    /// [`RECONNECT_TIMEOUT`], so an upstream that comes back half-open can't
    /// block a proxy that was already working. The limit is on the handshake
    /// only; a transport-level (reqwest) timeout would also cut off
    /// long-running tool streams.
    pub(super) async fn ensure_connected(&self) -> Result<Arc<UpstreamSession>, ErrorData> {
        // Counted from the request's arrival: requests queued behind a hung
        // reconnect fail with it instead of each waiting out a full attempt.
        let deadline = self.reconnect_deadline();
        let _connecting = self.connecting.lock().await;
        if self.shutdown.is_cancelled() {
            return Err(ErrorData::internal_error(
                "remote MCP proxy is shut down",
                None,
            ));
        }
        if let Some(session) = self.session.live() {
            return Ok(session);
        }

        let service = tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => {
                return Err(ErrorData::internal_error("remote MCP proxy is shut down", None));
            }
            // The first connection may have come and gone while this request
            // was queued, which makes this a reconnect after all.
            result = self.connect_by(deadline.or_else(|| self.reconnect_deadline())) => match result {
                Ok(service) => service,
                Err(error) => {
                    log::warn!("failed to connect to remote MCP server: {}", error.message);
                    return Err(error);
                }
            },
        };
        let session = UpstreamSession::new(service);
        self.session.set(session.clone());
        Ok(session)
    }

    /// When a request arriving now stops waiting for a new connection.
    fn reconnect_deadline(&self) -> Option<tokio::time::Instant> {
        self.session
            .is_reconnect()
            .then(|| tokio::time::Instant::now() + RECONNECT_TIMEOUT)
    }

    async fn connect_by(
        &self,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<RunningService<RoleClient, RemoteClientHandler>, ErrorData> {
        let Some(deadline) = deadline else {
            return self.connect().await;
        };
        // `timeout_at` polls the connect before it looks at the time, and
        // that first poll already sends a handshake nobody would wait for.
        if tokio::time::Instant::now() >= deadline {
            return Err(reconnect_timed_out());
        }
        tokio::time::timeout_at(deadline, self.connect())
            .await
            .unwrap_or_else(|_| Err(reconnect_timed_out()))
    }

    async fn connect(&self) -> Result<RunningService<RoleClient, RemoteClientHandler>, ErrorData> {
        let transport = self.connect_transport().await.map_err(|err| {
            // Client-credentials build errors never quote a URL.
            let reason = if self.client_credentials_mode() {
                format!("{err:#}")
            } else {
                build_error_text(&self.cli, &err)
            };
            ErrorData::internal_error(
                format!("failed to build remote MCP transport: {reason}"),
                None,
            )
        })?;
        // Two connect branches: client-credentials mode serves through the
        // auth adapter transport, everything else through a plain HTTP client.
        // `connect_error_text` picks the matching diagnostics.
        let result = match transport {
            UpstreamTransport::Plain(transport) => {
                rmcp::service::serve_client(RemoteClientHandler, transport).await
            }
            UpstreamTransport::Authenticated(transport) => {
                rmcp::service::serve_client(RemoteClientHandler, transport).await
            }
        };
        result.map_err(|err| {
            ErrorData::internal_error(
                format!(
                    "failed to connect to remote MCP server: {}",
                    self.connect_error_text(err)
                ),
                None,
            )
        })
    }

    /// The handshake error to return and log.
    fn connect_error_text(&self, err: ClientInitializeError) -> String {
        if self.client_credentials_mode() {
            oauth_connect_error_text(&err)
        } else {
            handshake_error_text(&self.cli, err)
        }
    }

    async fn connect_transport(&self) -> anyhow::Result<UpstreamTransport> {
        if self.client_credentials_mode() {
            Ok(UpstreamTransport::Authenticated(
                build_client_credentials_transport(&self.cli).await?,
            ))
        } else {
            Ok(UpstreamTransport::Plain(build_transport(&self.cli).await?))
        }
    }
}
