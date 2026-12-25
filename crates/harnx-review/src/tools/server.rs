// SPDX-License-Identifier: MIT OR Apache-2.0

//! Running the toolset next to the HTTP server.

use super::{mcp::EXIT_GRACE, ReviewTools};
use crate::reviews::ReviewStore;
use anyhow::Context as _;
use futures_util::{future::Shared, FutureExt as _};
use harnx_core::instance::{ServerScope, HARNX_SERVER_SCOPE, SHARED_SCOPE};
use harnx_nats_common::connect::NatsConnection;
use std::{future::Future, pin::Pin, sync::Arc};
use tokio::task::JoinError;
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

/// One HTTP listener, the name failures report it by, and the router it serves.
pub struct HttpListener {
    /// Such as `review` or `attachment`: errors say "<name> listener failed".
    pub name: &'static str,
    pub listener: tokio::net::TcpListener,
    pub router: axum::Router,
}

type Unit = Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send>>;

/// Serves every HTTP listener, and a tool server when one is given, until `shutdown` resolves
/// or any of them stops. Listeners shut down gracefully together, then the tool server is
/// cancelled and joined, so tools deregister while NATS is still connected. A listener that
/// fails or stops on its own stops the others and fails the process, as does a tool server
/// failure.
///
/// Whatever still runs [`EXIT_GRACE`] after `ending` is cancelled is given up. That is no failure,
/// but one from before then still is.
pub async fn serve_with_http<T, F>(
    listeners: Vec<HttpListener>,
    reviews: Option<Arc<ReviewStore>>,
    tool_server: Option<T>,
    shutdown: impl Future<Output = ()> + Send + 'static,
    ending: CancellationToken,
) -> anyhow::Result<()>
where
    T: FnOnce(CancellationToken) -> F,
    F: Future<Output = anyhow::Result<()>> + Send + 'static,
{
    let units = listeners.into_iter().map(http_unit).collect();
    supervise(units, reviews, tool_server, shutdown, ending).await
}

type Starter = Box<dyn FnOnce(CancellationToken) -> Unit + Send>;

/// A supervised listener: its name for errors, and how to run it.
type Named = (&'static str, Starter);

fn http_unit(
    HttpListener {
        name,
        listener,
        router,
    }: HttpListener,
) -> Named {
    let start: Starter = Box::new(move |stop: CancellationToken| -> Unit {
        Box::pin(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(stop.cancelled_owned())
                .await
                .map_err(anyhow::Error::from)
        })
    });
    (name, start)
}

async fn supervise<T, F>(
    units: Vec<Named>,
    reviews: Option<Arc<ReviewStore>>,
    tool_server: Option<T>,
    shutdown: impl Future<Output = ()> + Send + 'static,
    ending: CancellationToken,
) -> anyhow::Result<()>
where
    T: FnOnce(CancellationToken) -> F,
    F: Future<Output = anyhow::Result<()>> + Send + 'static,
{
    let given_up = grace_after(ending).shared();
    let stop = CancellationToken::new();
    let tool_server = tool_server.map(|start| {
        let future = start(stop.clone());
        // The guard also cancels when the task panics, so the listeners still stop.
        let guard = stop.clone().drop_guard();
        tokio::spawn(async move {
            let _guard = guard;
            future.await
        })
    });
    let watcher = {
        let stop = stop.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = shutdown => stop.cancel(),
                _ = stop.cancelled() => {}
            }
            // Event streams never end on their own; end them so graceful shutdown can finish.
            if let Some(store) = reviews {
                store.events.stop();
            }
        })
    };
    let mut fronts = tokio::task::JoinSet::new();
    let mut names = std::collections::HashMap::new();
    for (name, unit) in units {
        let stop = stop.clone();
        let handle = fronts.spawn(async move {
            // Cancels the siblings even when this listener panics.
            let _guard = stop.clone().drop_guard();
            let result = unit(stop.clone()).await;
            match result {
                Ok(()) if stop.is_cancelled() => Ok(()),
                Ok(()) => Err(anyhow::anyhow!("{name} listener stopped unexpectedly")),
                Err(error) => Err(error.context(format!("{name} listener failed"))),
            }
        });
        names.insert(handle.id(), name);
    }
    let mut first_error = None;
    while let Some(Some(joined)) = unless(&given_up, fronts.join_next_with_id()).await {
        let result = joined.map(|(_, result)| result).unwrap_or_else(|error| {
            let name = names.get(&error.id()).copied().unwrap_or("HTTP");
            Err(anyhow::Error::from(error).context(format!("{name} listener panicked")))
        });
        keep_first(&mut first_error, result);
    }
    stop.cancel();
    let _ = watcher.await;
    if let Some(task) = tool_server {
        let result = unless(&given_up, task).await.map_or(Ok(()), tools_result);
        keep_first(&mut first_error, result);
    }
    first_error.map_or(Ok(()), Err)
}

async fn grace_after(ending: CancellationToken) {
    ending.cancelled().await;
    tokio::time::sleep(EXIT_GRACE).await;
}

fn tools_result(joined: Result<anyhow::Result<()>, JoinError>) -> anyhow::Result<()> {
    joined
        .context("reviews tool server panicked")?
        .context("reviews tool server failed")
}

/// What `work` returns, unless `given_up` resolves first. Work that is already done still counts.
async fn unless<T>(
    given_up: &Shared<impl Future<Output = ()>>,
    work: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        done = work => Some(done),
        () = given_up.clone() => None,
    }
}

/// Keeps the first failure as the process error and logs any later ones.
fn keep_first(first: &mut Option<anyhow::Error>, result: anyhow::Result<()>) {
    match (result, first.is_some()) {
        (Ok(()), _) => {}
        (Err(error), false) => *first = Some(error),
        (Err(error), true) => eprintln!("harnx-review: another unit also failed: {error:#}"),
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use tokio::net::{TcpListener, TcpStream};

    type NoTools = fn(CancellationToken) -> std::future::Ready<anyhow::Result<()>>;

    async fn listener() -> (HttpListener, SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = axum::Router::new().route("/", axum::routing::get(|| async { "ok" }));
        let listener = HttpListener {
            name: "review",
            listener,
            router,
        };
        (listener, addr)
    }

    async fn closed(addr: SocketAddr) -> bool {
        TcpStream::connect(addr).await.is_err()
    }

    fn failing(after: std::time::Duration) -> Named {
        let start: Starter = Box::new(move |_stop| -> Unit {
            Box::pin(async move {
                tokio::time::sleep(after).await;
                Err(anyhow::anyhow!("listener broke"))
            })
        });
        ("attachment", start)
    }

    fn http(listener: HttpListener) -> Named {
        http_unit(listener)
    }

    fn panicking() -> Named {
        let start: Starter = Box::new(|_stop| -> Unit {
            Box::pin(async {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                panic!("listener panicked on purpose")
            })
        });
        ("attachment", start)
    }

    /// As when a page request and an MCP client both hang after a listener broke.
    #[tokio::test]
    async fn giving_up_on_what_still_runs_keeps_the_first_failure() {
        let stuck: Starter = Box::new(|_stop| -> Unit { Box::pin(std::future::pending()) });
        let ending = CancellationToken::new();
        let tools = {
            let ending = ending.clone();
            move |stop: CancellationToken| async move {
                stop.cancelled().await;
                ending.cancel();
                std::future::pending().await
            }
        };
        let served = supervise(
            vec![("review", stuck), failing(std::time::Duration::ZERO)],
            None,
            Some(tools),
            std::future::pending(),
            ending,
        );
        let served = tokio::time::timeout(EXIT_GRACE * 3, served).await;
        let error = served.expect("it gives up").unwrap_err();
        assert!(format!("{error:#}").contains("listener broke"), "{error:#}");
    }

    #[tokio::test]
    async fn shutdown_closes_every_listener() {
        let (first, first_addr) = listener().await;
        let (second, second_addr) = listener().await;
        let (signal, wait) = tokio::sync::oneshot::channel::<()>();
        let served = tokio::spawn(serve_with_http(
            vec![first, second],
            None,
            None::<NoTools>,
            async move {
                let _ = wait.await;
            },
            CancellationToken::new(),
        ));
        assert!(!closed(first_addr).await && !closed(second_addr).await);
        signal.send(()).unwrap();
        served.await.unwrap().unwrap();
        assert!(closed(first_addr).await && closed(second_addr).await);
    }

    #[tokio::test]
    async fn either_listener_failing_stops_both_and_fails() {
        for failing_first in [true, false] {
            let (healthy, addr) = listener().await;
            let broken = failing(std::time::Duration::from_millis(50));
            let units = if failing_first {
                vec![broken, http(healthy)]
            } else {
                vec![http(healthy), broken]
            };
            let error = supervise(
                units,
                None,
                None::<NoTools>,
                std::future::pending(),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
            assert!(format!("{error:#}").contains("listener broke"), "{error:#}");
            // The failure names the listener that broke, not the healthy one.
            assert!(
                error.to_string().contains("attachment listener failed"),
                "{error:#}"
            );
            assert!(closed(addr).await);
        }
    }

    #[tokio::test]
    async fn a_listener_ending_on_its_own_is_a_failure() {
        let (healthy, addr) = listener().await;
        let ended: Starter = Box::new(|_stop| -> Unit { Box::pin(async { Ok(()) }) });
        let ended = ("attachment", ended);
        let error = supervise(
            vec![http(healthy), ended],
            None,
            None::<NoTools>,
            std::future::pending(),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("attachment listener stopped unexpectedly"),
            "{error:#}"
        );
        assert!(closed(addr).await);
    }

    #[tokio::test]
    async fn a_panicking_listener_stops_the_others_and_fails() {
        let (healthy, addr) = listener().await;
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            supervise(
                vec![http(healthy), panicking()],
                None,
                None::<NoTools>,
                std::future::pending(),
                CancellationToken::new(),
            ),
        )
        .await
        .expect("a panicking listener must not leave its siblings running")
        .unwrap_err();
        assert!(error.to_string().contains("panicked"), "{error:#}");
        assert!(closed(addr).await);
    }

    #[tokio::test]
    async fn the_first_failure_is_the_one_returned() {
        let (healthy, addr) = listener().await;
        // The listener fails first; the tool server fails once it sees the stop signal.
        let tools = |stop: CancellationToken| async move {
            stop.cancelled().await;
            Err(anyhow::anyhow!("tool server broke"))
        };
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            supervise(
                vec![http(healthy), failing(std::time::Duration::from_millis(50))],
                None,
                Some(tools),
                std::future::pending(),
                CancellationToken::new(),
            ),
        )
        .await
        .expect("a failing listener must stop the tool server")
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("listener broke"), "{message}");
        assert!(!message.contains("tool server broke"), "{message}");
        assert!(closed(addr).await);
    }

    #[tokio::test]
    async fn a_panicking_tool_server_stops_the_listeners_and_fails() {
        let (healthy, addr) = listener().await;
        let tools = |_stop: CancellationToken| async {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            panic!("tool server panicked on purpose")
        };
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            supervise(
                vec![http(healthy)],
                None,
                Some(tools),
                std::future::pending(),
                CancellationToken::new(),
            ),
        )
        .await
        .expect("a panicking tool server must stop the listeners")
        .unwrap_err();
        assert!(
            error.to_string().contains("tool server panicked"),
            "{error:#}"
        );
        assert!(closed(addr).await);
    }
}
