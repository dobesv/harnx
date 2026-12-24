//! Dispatcher stop/deadline policy regressions (final feature review COV-1):
//! pre-cancel sends nothing, cancelling a pending invocation is recoverable
//! with no renewal/replay, and the overall invocation deadline surfaces as a
//! recoverable transport error. These live apart from `dispatch_wire.rs` and
//! `dispatch_auth.rs`; they cover the stop policy in `Dispatcher::invoke`
//! itself, which neither suite exercised.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use harnx_openapi_tools::dispatch::{DispatchConfig, Dispatcher};
use harnx_openapi_tools::{Catalog, SpecDocument};
use harnx_toolset::{ToolInvokeError, Toolset};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

use crate::dispatch_recorder::{
    assert_listener_untouched, MockRecorder, PlannedResponse, RecordedRequest,
};

const CLIENT_SECRET: &str = "sec-stop-8f1b +/=";
const HELD_TOKEN: &str = "tok-held-4c2a+/=";

fn ping_catalog() -> Catalog {
    let document = SpecDocument::from_value(json!({
        "openapi": "3.0.3",
        "info": {"title": "Dispatch Stop Test API", "version": "1.0.0"},
        "paths": {
            "/ping": {
                "get": {
                    "operationId": "ping",
                    "responses": {"200": {"description": "ok"}}
                }
            }
        }
    }))
    .unwrap();
    Catalog::build(&document, "stopapi").unwrap()
}

fn stop_config(port: u16) -> DispatchConfig {
    let mut config = DispatchConfig {
        base_url: Some(format!("http://127.0.0.1:{port}/api")),
        ..Default::default()
    };
    config.allow_destination("127.0.0.1", Some(port));
    config
}

fn recoverable(error: ToolInvokeError) -> Value {
    let ToolInvokeError::Recoverable(text) = error else {
        panic!("expected ToolInvokeError::Recoverable, got {error:?}")
    };
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("non-JSON error payload {text}: {error}"))
}

fn assert_stop_error(payload: &Value, message: &str) {
    assert_eq!(payload["error"]["kind"], "transport_error", "{payload}");
    assert_eq!(payload["error"]["message"], message, "{payload}");
    assert!(payload["error"].get("status").is_none(), "{payload}");
}

async fn wait_for_requests(requests: &Arc<Mutex<Vec<RecordedRequest>>>, count: usize) {
    // Only a guard against a hang; a loaded machine can take seconds.
    tokio::time::timeout(Duration::from_secs(15), async {
        while requests.lock().unwrap().len() < count {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("upstream never recorded {count} requests"));
}

/// One-request-per-connection local server that records the request and then
/// holds the connection open. `gated` servers answer HTTP 401 only after
/// [`HangingApi::release`]; plain servers never answer.
struct HangingApi {
    port: u16,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    release: Arc<tokio::sync::Notify>,
    task: tokio::task::JoinHandle<()>,
}

impl HangingApi {
    async fn spawn(gated: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let release = Arc::new(tokio::sync::Notify::new());
        let task = tokio::spawn(serve(
            listener,
            Arc::clone(&requests),
            Arc::clone(&release),
            gated,
        ));
        Self {
            port,
            requests,
            release,
            task,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn recorded_requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    fn release(&self) {
        self.release.notify_waiters();
    }
}

impl Drop for HangingApi {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(
    listener: TcpListener,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    release: Arc<tokio::sync::Notify>,
    gated: bool,
) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let requests = Arc::clone(&requests);
        let release = Arc::clone(&release);
        tokio::spawn(async move {
            hold_connection(stream, requests, release, gated).await;
        });
    }
}

async fn hold_connection(
    stream: TcpStream,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    release: Arc<tokio::sync::Notify>,
    gated: bool,
) {
    let mut reader = BufReader::new(stream);
    let Some(request) = read_request(&mut reader).await else {
        return;
    };
    requests.lock().unwrap().push(request);
    let mut stream = reader.into_inner();
    if gated {
        release.notified().await;
        let _ = stream
            .write_all(
                b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await;
    } else {
        std::future::pending::<()>().await;
    }
}

async fn read_request(reader: &mut BufReader<TcpStream>) -> Option<RecordedRequest> {
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).await.ok()? == 0 {
        return None;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();

    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await.ok()? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.trim_end_matches(['\r', '\n']).split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    let content_length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body).await.ok()?;
    }

    Some(RecordedRequest {
        method,
        target,
        headers,
        body,
    })
}

#[tokio::test]
async fn pre_cancelled_invocation_sends_nothing() {
    harnx_core::require_nextest();
    // No accept loop: any connection attempt would wait in the backlog and
    // leave a pending accept, which the listener assertion detects.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let dispatcher = Dispatcher::new(ping_catalog(), stop_config(port)).unwrap();

    let cancel = CancellationToken::new();
    cancel.cancel();
    let payload = recoverable(
        dispatcher
            .invoke("ping", json!({}), cancel)
            .await
            .unwrap_err(),
    );
    assert_stop_error(&payload, "API invocation cancelled");
    assert_listener_untouched(&listener).await;
}

#[tokio::test]
async fn cancelling_pending_invocation_is_recoverable_and_never_replays() {
    harnx_core::require_nextest();
    let token_srv = MockRecorder::spawn_http(Arc::new(|_| {
        PlannedResponse::json(
            "200 OK",
            vec![],
            json!({
                "access_token": HELD_TOKEN,
                "token_type": "Bearer",
                "expires_in": 3600
            })
            .to_string(),
        )
    }))
    .await;
    let api = HangingApi::spawn(true).await;
    let secret_dir = tempfile::TempDir::new().unwrap();
    let secret_file = secret_dir.path().join("client-secret");
    std::fs::write(&secret_file, format!("{CLIENT_SECRET}\r\n")).unwrap();

    let mut config = DispatchConfig {
        base_url: Some(api.url("/api")),
        oauth_token_url: Some(token_srv.url("/token")),
        oauth_client_id: Some("svc-stop-client".to_string()),
        oauth_client_secret_file: Some(secret_file),
        ..Default::default()
    };
    config.allow_destination("127.0.0.1", Some(token_srv.port));
    config.allow_destination("127.0.0.1", Some(api.port));

    let dispatcher = Dispatcher::new(ping_catalog(), config).unwrap();
    let cancel = CancellationToken::new();
    // Cancel from a separate task once the held request reached the upstream.
    let canceller = {
        let cancel = cancel.clone();
        let requests = Arc::clone(&api.requests);
        tokio::spawn(async move {
            wait_for_requests(&requests, 1).await;
            cancel.cancel();
        })
    };

    let payload = recoverable(
        dispatcher
            .invoke("ping", json!({}), cancel)
            .await
            .unwrap_err(),
    );
    assert_stop_error(&payload, "API invocation cancelled");
    canceller.await.unwrap();

    let requests = api.recorded_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].target, "/api/ping");
    assert_eq!(
        requests[0].header("authorization"),
        Some(format!("Bearer {HELD_TOKEN}").as_str())
    );
    assert_eq!(
        token_srv.request_count(),
        1,
        "exactly one token acquisition before the cancel"
    );

    // The held GET is replay-eligible, so an uncancelled invocation would
    // renew the token and resend on this 401. A stopped invocation must do
    // neither: the in-flight exchange is dropped, never completed.
    api.release();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        api.request_count(),
        1,
        "cancelled invocation must not resend the request"
    );
    assert_eq!(
        token_srv.request_count(),
        1,
        "cancelled invocation must not renew the token"
    );
}

#[tokio::test]
async fn invocation_deadline_times_out_recoverably_without_sixty_second_wait() {
    harnx_core::require_nextest();
    // The server never answers, so only the dispatcher's overall invocation
    // deadline ends this call. The seam shortens it below the client's own
    // 30 s window; production keeps the 60 s default pinned in
    // `dispatch::stop_policy_tests`. It still leaves a slow machine time to
    // send the request, and the paused clock then skips the rest of it.
    let api = HangingApi::spawn(false).await;
    let mut dispatcher = Dispatcher::new(ping_catalog(), stop_config(api.port)).unwrap();
    dispatcher.set_invocation_timeout_for_tests(Duration::from_secs(20));
    let invocation = tokio::spawn(async move {
        dispatcher
            .invoke("ping", json!({}), CancellationToken::new())
            .await
    });
    wait_for_requests(&api.requests, 1).await;
    tokio::time::pause();

    let payload = recoverable(invocation.await.unwrap().unwrap_err());
    assert_stop_error(&payload, "API invocation timed out");
    assert_eq!(
        api.request_count(),
        1,
        "deadline fires after the single send"
    );
    assert_eq!(api.recorded_requests()[0].target, "/api/ping");
}
