//! `--mcp-stdio` after the upstream session is lost: the request that finds
//! out fails once, and the next one runs on a new session through the same
//! proxy process.

use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Context, Result};
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::{Peer, RoleClient, RunningService, ServiceError};
use serde_json::{json, Value};

use crate::common::{
    spawn_proxy_client_env, stderr_wait_eof, text_content, tool_args, CapturedStderr,
    TestClientHandler,
};
use crate::shared_nats::fixture::poll_until;
use crate::shared_nats::upstream::MockUpstream;

const LOST: &str = "the upstream connection was lost";
const BEARER: &str = "stdio-reconnect-bearer-7731";

struct StdioProxy {
    client: RunningService<RoleClient, TestClientHandler>,
    stderr: CapturedStderr,
}

impl StdioProxy {
    async fn start(url: &str, extra: &[&str]) -> Result<Self> {
        harnx_core::require_nextest();
        let args: Vec<String> = ["--mcp-stdio", "--url", url]
            .iter()
            .chain(extra)
            .map(|arg| arg.to_string())
            .collect();
        let (client, _methods, stderr) = spawn_proxy_client_env(&args, &[]).await?;
        Ok(Self { client, stderr })
    }

    fn peer(&self) -> Peer<RoleClient> {
        self.client.peer().clone()
    }

    async fn echo(&self, text: &str) -> Result<()> {
        let result = call(&self.peer(), "echo", json!({ "text": text })).await?;
        let payload: Value = serde_json::from_str(&text_content(&result))?;
        assert_eq!(payload["text"], text);
        Ok(())
    }

    /// The JSON-RPC error a failing echo returns, serialized as the client
    /// received it.
    async fn echo_error(&self, text: &str) -> String {
        error_frame(call(&self.peer(), "echo", json!({ "text": text })).await)
    }

    /// Stop the proxy and return everything it logged.
    async fn stop(self) -> Result<String> {
        self.client.cancel().await?;
        anyhow::ensure!(
            stderr_wait_eof(&self.stderr, Duration::from_secs(10)).await,
            "proxy stderr never closed"
        );
        Ok(self.stderr.text())
    }
}

async fn call(
    peer: &Peer<RoleClient>,
    tool: &'static str,
    args: Value,
) -> Result<CallToolResult, ServiceError> {
    peer.call_tool(CallToolRequestParams::new(tool).with_arguments(tool_args(args)))
        .await
}

fn error_frame<T: std::fmt::Debug>(result: Result<T, ServiceError>) -> String {
    match result.expect_err("the request must fail") {
        ServiceError::McpError(error) => serde_json::to_string(&error).expect("error frame"),
        other => panic!("expected a JSON-RPC error from the proxy, got {other}"),
    }
}

fn assert_lost_lines(stderr: &str, expected: usize) {
    let lines = stderr.lines().filter(|line| line.contains(LOST)).count();
    assert_eq!(lines, expected, "{stderr}");
}

/// B1: the upstream answers one call with 404. That call fails and is never
/// sent again; the next one runs on a new session.
#[tokio::test(flavor = "multi_thread")]
async fn expired_session_is_replaced_without_replaying_the_call() -> Result<()> {
    let upstream = MockUpstream::spawn().await?;
    let state = &upstream.state;
    let proxy = StdioProxy::start(&upstream.url, &[]).await?;
    proxy.echo("before").await?;
    let sessions = state.initialize_count.load(Ordering::SeqCst);

    state.expire_next_tool_post.store(true, Ordering::SeqCst);
    let error = proxy.echo_error("expired").await;
    assert!(error.contains("Session expired"), "{error}");
    assert_eq!(state.tool_posts.load(Ordering::SeqCst), 2);
    assert_eq!(state.initialize_count.load(Ordering::SeqCst), sessions);

    proxy.echo("after").await?;
    assert_eq!(state.initialize_count.load(Ordering::SeqCst), sessions + 1);
    assert_eq!(state.tool_posts.load(Ordering::SeqCst), 3);
    assert_eq!(state.executed.names(), ["echo", "echo"]);

    assert_lost_lines(&proxy.stop().await?, 1);
    upstream.shutdown().await;
    Ok(())
}

/// B2: the upstream process restarts on the same address and knows none of
/// the old sessions. The first request finds that out; the next reconnects.
#[tokio::test(flavor = "multi_thread")]
async fn restarted_upstream_is_reconnected_by_the_same_proxy() -> Result<()> {
    // A second handle on the socket keeps the port ours between the two
    // upstreams.
    let socket = std::net::TcpListener::bind("127.0.0.1:0")?;
    socket.set_nonblocking(true)?;
    let first = MockUpstream::spawn_on(tokio::net::TcpListener::from_std(socket.try_clone()?)?)?;
    let proxy = StdioProxy::start(&first.url, &[]).await?;
    proxy.echo("before").await?;
    first.shutdown().await;

    let second = MockUpstream::spawn_on(tokio::net::TcpListener::from_std(socket)?)?;
    let error = error_frame(proxy.peer().list_tools(None).await);
    assert!(error.contains("Session expired"), "{error}");
    assert_eq!(second.state.list_count.load(Ordering::SeqCst), 1);

    proxy.echo("after").await?;
    assert_eq!(second.state.initialize_count.load(Ordering::SeqCst), 1);
    assert_eq!(second.state.executed.names(), ["echo"]);

    assert_lost_lines(&proxy.stop().await?, 1);
    second.shutdown().await;
    Ok(())
}

/// B3: the bearer stays out of errors and logs from the loss to the
/// reconnect, including a reconnect the upstream refuses by echoing it.
#[tokio::test(flavor = "multi_thread")]
async fn bearer_stays_secret_across_loss_and_reconnect() -> Result<()> {
    let upstream = MockUpstream::spawn().await?;
    let state = &upstream.state;
    state.require("authorization", &format!("Bearer {BEARER}"));
    let proxy = StdioProxy::start(&upstream.url, &["--bearer-token", BEARER]).await?;
    proxy.echo("before").await?;

    state.expire_next_tool_post.store(true, Ordering::SeqCst);
    let lost = proxy.echo_error("expired").await;
    assert!(!lost.contains(BEARER), "{lost}");

    state.fail_initialize.store(true, Ordering::SeqCst);
    let refused = proxy.echo_error("refused").await;
    assert!(refused.contains("initialize refused for"), "{refused}");
    assert!(!refused.contains(BEARER), "{refused}");

    state.fail_initialize.store(false, Ordering::SeqCst);
    proxy.echo("after").await?;

    let stderr = proxy.stop().await?;
    assert_lost_lines(&stderr, 1);
    assert!(stderr.contains("initialize refused for"), "{stderr}");
    assert!(!stderr.contains(BEARER), "{stderr}");
    upstream.shutdown().await;
    Ok(())
}

/// A loopback listener, and a connection already accepted from it. Once the
/// listener closes, the connection keeps the port in use, so no parallel
/// test is given it, and new connects are refused. A bound socket that
/// doesn't listen would hold the port too, but macOS leaves connects to it
/// hanging.
fn listener_with_held_port() -> Result<(tokio::net::TcpListener, [std::net::TcpStream; 2])> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let connecting = std::net::TcpStream::connect(listener.local_addr()?)?;
    let (accepted, _) = listener.accept()?;
    listener.set_nonblocking(true)?;
    let listener = tokio::net::TcpListener::from_std(listener)?;
    Ok((listener, [connecting, accepted]))
}

/// The credentials in `--url` stay out of errors and logs when a reconnect
/// fails, while the reason stays in: the upstream refuses the handshake and
/// echoes them, answers with a status, or isn't there.
#[tokio::test(flavor = "multi_thread")]
async fn url_secrets_stay_out_of_failed_reconnects() -> Result<()> {
    let (listener, _held_port) = listener_with_held_port()?;
    let upstream = MockUpstream::spawn_on(listener)?;
    let state = &upstream.state;
    let address = upstream.url.strip_prefix("http://").context("http URL")?;
    let url = format!("http://url-user-1101:url-pass-2202@{address}?api_key=url-key-3303");
    // `url-user-1101:url-pass-2202`, as reqwest sends it.
    let basic = "dXJsLXVzZXItMTEwMTp1cmwtcGFzcy0yMjAy";
    let proxy = StdioProxy::start(&url, &[]).await?;
    proxy.echo("before").await?;
    state.expire_next_tool_post.store(true, Ordering::SeqCst);
    let mut output = proxy.echo_error("expired").await;

    state.fail_initialize.store(true, Ordering::SeqCst);
    let refused = proxy.echo_error("refused").await;
    assert!(
        refused.contains("initialize refused for Basic [redacted]"),
        "{refused}"
    );
    state.require("x-missing", "anything");
    let status = proxy.echo_error("status").await;
    assert!(status.contains("401"), "{status}");
    upstream.shutdown().await;
    let unreachable = proxy.echo_error("unreachable").await;
    assert!(unreachable.contains("tcp connect error"), "{unreachable}");

    let stderr = proxy.stop().await?;
    for reason in ["initialize refused for", "401", "tcp connect error"] {
        assert!(stderr.contains(reason), "{reason}: {stderr}");
    }
    output.extend([refused, status, unreachable, stderr]);
    for secret in ["url-user-1101", "url-pass-2202", "url-key-3303", basic] {
        assert!(!output.contains(secret), "{secret}: {output}");
    }
    Ok(())
}

/// A JSON-RPC error and a failed tool result are answers from a working
/// session, so both leave the connection in place.
#[tokio::test(flavor = "multi_thread")]
async fn upstream_errors_keep_the_connection() -> Result<()> {
    let upstream = MockUpstream::spawn().await?;
    let state = &upstream.state;
    let proxy = StdioProxy::start(&upstream.url, &[]).await?;
    proxy.echo("before").await?;
    let sessions = state.initialize_count.load(Ordering::SeqCst);

    let error = error_frame(call(&proxy.peer(), "leak", json!({ "text": "x" })).await);
    assert!(error.contains("upstream saw headers"), "{error}");
    let failed = call(
        &proxy.peer(),
        "big",
        json!({ "bytes": 1, "is_error": true }),
    )
    .await?;
    assert_eq!(failed.is_error, Some(true));

    proxy.echo("after").await?;
    assert_eq!(state.initialize_count.load(Ordering::SeqCst), sessions);
    assert_lost_lines(&proxy.stop().await?, 0);
    upstream.shutdown().await;
    Ok(())
}

/// Two calls run on one session and both lose it, the second only after a
/// new session has taken over. The late failure must not drop the new one,
/// and the lost connection is logged once.
#[tokio::test(flavor = "multi_thread")]
async fn late_failure_on_an_old_session_keeps_the_new_one() -> Result<()> {
    let upstream = MockUpstream::spawn().await?;
    let state = &upstream.state;
    let proxy = StdioProxy::start(&upstream.url, &[]).await?;
    proxy.echo("before").await?;
    let sessions = state.initialize_count.load(Ordering::SeqCst);

    let release = state.hold_next_expiry();
    let slow = tokio::spawn({
        let peer = proxy.peer();
        async move { call(&peer, "echo", json!({ "text": "slow" })).await }
    });
    assert!(
        poll_until(|| state.held_expiry_taken()).await,
        "the slow call never reached the upstream"
    );

    state.expire_next_tool_post.store(true, Ordering::SeqCst);
    let expired = proxy.echo_error("expired").await;
    assert!(expired.contains("Session expired"), "{expired}");
    proxy.echo("reconnected").await?;
    assert_eq!(state.initialize_count.load(Ordering::SeqCst), sessions + 1);

    release
        .send(())
        .ok()
        .context("the slow call was cancelled when its session was dropped")?;
    let late = error_frame(slow.await?);
    assert!(late.contains("Session expired"), "{late}");

    proxy.echo("still connected").await?;
    assert_eq!(state.initialize_count.load(Ordering::SeqCst), sessions + 1);
    assert_eq!(state.executed.names(), ["echo"; 3]);
    assert_lost_lines(&proxy.stop().await?, 1);
    upstream.shutdown().await;
    Ok(())
}
