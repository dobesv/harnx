//! Replacing a lost upstream connection: how long that may take, and what a
//! failed attempt reports.

use std::sync::Mutex as StdMutex;
use std::time::Duration;

use metrics_util::debugging::{DebugValue, DebuggingRecorder};
use tokio::net::{TcpListener, TcpSocket};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use super::connect::RECONNECT_TIMEOUT;
use super::tests::{accept_stalled_handshake, proxy_for_listener, proxy_for_url};
use super::*;
use crate::client_handler::RemoteClientHandler;

const LOST: &str = "the upstream connection was lost";

/// Collects this crate's warnings. nextest runs each test in its own
/// process, so installing it as the global logger is safe.
struct Warnings(StdMutex<Vec<String>>);

static WARNINGS: Warnings = Warnings(StdMutex::new(Vec::new()));

impl log::Log for Warnings {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Warn && metadata.target().starts_with("harnx_mcp_remote")
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            self.0.lock().unwrap().push(record.args().to_string());
        }
    }

    fn flush(&self) {}
}

fn capture_warnings() {
    harnx_core::require_nextest();
    log::set_logger(&WARNINGS).expect("nextest isolates the logger per test");
    log::set_max_level(log::LevelFilter::Warn);
}

fn warnings_containing(needle: &str) -> usize {
    let warnings = WARNINGS.0.lock().unwrap();
    warnings.iter().filter(|line| line.contains(needle)).count()
}

/// Give `proxy` a session whose transport has already closed.
async fn lose_a_session(proxy: &RemoteProxyServer) {
    let (client_io, _upstream_io) = tokio::io::duplex(4096);
    let service = rmcp::service::serve_directly(RemoteClientHandler, client_io, None);
    let session = UpstreamSession::new(service);
    proxy.session.set(session.clone());
    session.close().await.unwrap();
    assert!(session.peer().is_transport_closed());
}

/// An address that refuses connections while the socket is held. Closing a
/// listener instead would let a test running in parallel take the port.
fn refusing_address() -> (TcpSocket, std::net::SocketAddr) {
    let socket = TcpSocket::new_v4().unwrap();
    socket.bind(([127, 0, 0, 1], 0).into()).unwrap();
    let address = socket.local_addr().unwrap();
    (socket, address)
}

type Connected = Result<Arc<UpstreamSession>, ErrorData>;

fn request(proxy: &Arc<RemoteProxyServer>) -> JoinHandle<Connected> {
    let proxy = proxy.clone();
    tokio::spawn(async move { proxy.ensure_connected().await })
}

async fn failure(request: JoinHandle<Connected>) -> String {
    let error = request.await.unwrap().err().expect("no connection");
    error.message.into_owned()
}

async fn shut_down(proxy: &RemoteProxyServer) {
    timeout(Duration::from_secs(5), proxy.shutdown_remote())
        .await
        .expect("shutdown must not wait for the handshake")
        .unwrap();
}

/// A transport that closed while no request was running is replaced before
/// the next request uses it, and its loss is logged once.
#[tokio::test]
async fn idle_closed_transport_is_not_handed_out() {
    capture_warnings();
    let proxy = proxy_for_url("http://127.0.0.1:1/mcp");
    lose_a_session(&proxy).await;
    assert_eq!(warnings_containing(LOST), 0);
    assert!(proxy.session.live().is_none());
    assert!(proxy.session.live().is_none());
    assert_eq!(warnings_containing(LOST), 1);
}

/// The upstream comes back half-open: it accepts the connection and never
/// answers. The request that reconnects and the one queued behind it both
/// fail within one limit, and the next request tries again.
#[tokio::test]
async fn half_open_upstream_fails_reconnects_at_the_deadline() {
    capture_warnings();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = proxy_for_listener(&listener);
    lose_a_session(&proxy).await;

    let first = request(&proxy);
    let _stalled = accept_stalled_handshake(&listener).await;
    // Nothing but the timers can make progress now, so the paused clock
    // jumps straight to them.
    tokio::time::pause();
    let queued_at = tokio::time::Instant::now();
    let queued = request(&proxy);
    for error in [failure(first).await, failure(queued).await] {
        assert!(error.contains("timed out after 10 seconds"), "{error}");
    }
    assert!(
        queued_at.elapsed() < RECONNECT_TIMEOUT + Duration::from_secs(1),
        "the queued request waited out a second attempt"
    );
    assert_eq!(warnings_containing("timed out after 10 seconds"), 2);
    // The queued request may have used the moment it had left to connect.
    while timeout(Duration::from_secs(1), listener.accept())
        .await
        .is_ok()
    {}
    tokio::time::resume();

    let next = request(&proxy);
    let _stalled_again = accept_stalled_handshake(&listener).await;
    shut_down(&proxy).await;
    assert!(failure(next).await.contains("shut down"));
}

/// A request can still be queued when its deadline passes. It then uses the
/// session another request opened, or fails without starting a handshake.
#[tokio::test(start_paused = true)]
async fn expired_request_uses_a_live_session_but_opens_none() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = proxy_for_listener(&listener);
    let past_deadline = RECONNECT_TIMEOUT + Duration::from_secs(1);

    lose_a_session(&proxy).await;
    let connecting = proxy.connecting.lock().await;
    let mut queued = Box::pin(proxy.ensure_connected());
    assert!(timeout(past_deadline, &mut queued).await.is_err());
    drop(connecting);
    let error = queued.await.err().expect("the deadline has passed");
    assert!(error.message.contains("timed out"), "{}", error.message);
    // The paused clock only moves once no task has anything left to do.
    let handshake = timeout(Duration::from_secs(1), listener.accept()).await;
    assert!(handshake.is_err(), "an expired request opened a connection");

    let connecting = proxy.connecting.lock().await;
    let mut queued = Box::pin(proxy.ensure_connected());
    assert!(timeout(past_deadline, &mut queued).await.is_err());
    let (client_io, _upstream_io) = tokio::io::duplex(4096);
    let service = rmcp::service::serve_directly(RemoteClientHandler, client_io, None);
    let live = UpstreamSession::new(service);
    proxy.session.set(live.clone());
    drop(connecting);
    let used = queued.await.expect("there is a live session");
    assert!(Arc::ptr_eq(&used, &live));
}

/// The first connection has no deadline, however slow the upstream is.
#[tokio::test]
async fn first_connection_waits_as_long_as_it_takes() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = proxy_for_listener(&listener);
    let first = request(&proxy);
    let _stalled = accept_stalled_handshake(&listener).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3600)).await;
    // Runs after every timer the jump made due, and the tasks they wake.
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert!(!first.is_finished());
    tokio::time::resume();
    shut_down(&proxy).await;
    assert!(failure(first).await.contains("shut down"));
}

/// A refused connection names the reason, but not the URL's credentials.
#[tokio::test]
async fn refused_connection_keeps_url_secrets_out() {
    capture_warnings();
    let (_held, address) = refusing_address();
    let proxy = proxy_for_url(&format!(
        "http://user-1101:password-2202@{address}/mcp?api_key=query-3303"
    ));
    let error = failure(request(&proxy)).await;
    assert!(error.contains("tcp connect error"), "{error}");
    // Not even a redacted URL: secrets too short to redact would show.
    for secret in ["user-1101", "password-2202", "query-3303", "for url"] {
        assert!(!error.contains(secret), "{error}");
        assert_eq!(warnings_containing(secret), 0);
    }
    assert_eq!(warnings_containing("tcp connect error"), 1);
}

/// A bearer over plain HTTP is refused before anything is sent, in an error
/// that quotes the URL.
#[tokio::test]
async fn rejected_configuration_keeps_url_secrets_out() {
    use clap::Parser;

    let url = "http://user-1101:password-2202@mcp.example.com/mcp?api_key=query-3303";
    let cli = Cli::parse_from(["harnx-mcp-remote", "--url", url, "--bearer-token", "b"]);
    let proxy = Arc::new(RemoteProxyServer::new(cli).expect("no patch flags"));
    let error = failure(request(&proxy)).await;
    assert!(
        error.contains("non-HTTPS URL http://mcp.example.com/mcp;"),
        "{error}"
    );
}

/// A tool call that fails because the upstream can't be reached counts as a
/// failed call of that tool.
#[tokio::test]
async fn failed_connects_are_counted_as_failed_calls() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    // The test runtime runs every task on this thread.
    let _guard = metrics::set_default_local_recorder(&recorder);

    let (_held, address) = refusing_address();
    let proxy = proxy_for_url(&format!("http://{address}/mcp"));
    let (client_io, server_io) = tokio::io::duplex(4096);
    let server = rmcp::service::serve_directly(proxy, server_io, None);
    let client = rmcp::service::serve_directly((), client_io, None);
    let error = timeout(
        Duration::from_secs(5),
        client
            .peer()
            .call_tool(CallToolRequestParams::new("unreachable-tool")),
    )
    .await
    .unwrap()
    .expect_err("nothing listens");
    assert!(error.to_string().contains("tcp connect error"), "{error}");

    let calls: Vec<_> = snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .filter(|(key, ..)| key.key().name() == harnx_metrics::TOOL_CALLS_TOTAL)
        .map(|(key, _, _, value)| {
            let mut labels: Vec<_> = key
                .key()
                .labels()
                .map(|label| format!("{}={}", label.key(), label.value()))
                .collect();
            labels.sort();
            (labels.join(","), value)
        })
        .collect();
    assert_eq!(
        calls,
        [(
            "status=error,tool=unreachable-tool".to_owned(),
            DebugValue::Counter(1)
        )]
    );
    client.cancel().await.unwrap();
    server.cancel().await.unwrap();
}
