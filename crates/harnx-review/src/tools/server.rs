// SPDX-License-Identifier: MIT OR Apache-2.0

//! Running the toolset next to the HTTP server.

use super::ReviewTools;
use crate::reviews::ReviewStore;
use harnx_core::instance::{ServerScope, HARNX_SERVER_SCOPE, SHARED_SCOPE};
use harnx_nats_common::connect::NatsConnection;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// `HARNX_SERVER_SCOPE` when the worker set one, else the shared scope a standalone deployment
/// serves every worker from.
pub fn scope_from_env() -> ServerScope {
    std::env::var(HARNX_SERVER_SCOPE)
        .ok()
        .filter(|value| !value.is_empty())
        .map_or_else(
            || ServerScope::from_string(SHARED_SCOPE.to_owned()),
            ServerScope::from_string,
        )
}

/// Serves HTTP, and a tool server when one is given, until `shutdown` resolves or the tool
/// server stops. HTTP shuts down gracefully, then the tool server is cancelled and joined, so
/// tools deregister while NATS is still connected. A tool server failure stops HTTP too and is
/// returned.
pub async fn serve_with_http<T, F>(
    listener: tokio::net::TcpListener,
    router: axum::Router,
    reviews: Option<Arc<ReviewStore>>,
    tool_server: Option<T>,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()>
where
    T: FnOnce(CancellationToken) -> F,
    F: std::future::Future<Output = anyhow::Result<()>> + Send + 'static,
{
    let stop = CancellationToken::new();
    let tool_server = tool_server.map(|start| {
        let future = start(stop.clone());
        let stop = stop.clone();
        tokio::spawn(async move {
            let result = future.await;
            stop.cancel();
            result
        })
    });
    let signal = stop.clone();
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = shutdown => signal.cancel(),
                _ = signal.cancelled() => {}
            }
            if let Some(store) = reviews {
                store.events.stop();
            }
        })
        .await?;
    stop.cancel();
    match tool_server {
        Some(task) => anyhow::Context::context(task.await?, "reviews tool server failed"),
        None => Ok(()),
    }
}

/// Registers the toolset and serves calls until `shutdown` is cancelled, then deregisters.
pub async fn serve(
    tools: Arc<ReviewTools>,
    connection: NatsConnection,
    scope: ServerScope,
    shutdown: CancellationToken,
) -> anyhow::Result<()> {
    harnx_toolset_server::serve_with_shutdown(
        tools,
        scope,
        connection,
        harnx_toolset_server::ServeLifecycle::new(shutdown, None),
    )
    .await
}
