//! A pod whose HTTP replies the test writes by hand: broken ones, and one that
//! shows what the gateway's own RMCP client logs. Nothing on this server's side
//! uses RMCP, so every RMCP record comes from the gateway.
use super::*;
use axum::body::{Body, Bytes};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use harnx_core::logging::{init_with, LogDest, LogSettings};
use harnx_telemetry::TelemetryOptions;
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};
use tracing::Instrument;

const SENTINEL: &[u8] = b"sentinel file contents that no log may hold";

fn json_response(body: impl Into<Body>) -> Response {
    ([(header::CONTENT_TYPE, "application/json")], body.into()).into_response()
}

fn result_body(id: &Value, result: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
}

/// Serve `reply`, given the request ID, as the answer to every tool call.
async fn raw_pod(reply: impl Fn(&Value) -> Response + Clone + Send + Sync + 'static) -> u16 {
    let answer = move |body: Bytes| async move {
        let request: Value = serde_json::from_slice(&body).unwrap();
        let id = &request["id"];
        match request["method"].as_str().unwrap() {
            "tools/call" => reply(id),
            "initialize" => json_response(result_body(
                id,
                json!({
                    "protocolVersion": request["params"]["protocolVersion"],
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "raw-pod", "version": "0"},
                }),
            )),
            _ if id.is_null() => StatusCode::ACCEPTED.into_response(),
            _ => json_response(
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": -32601, "message": "Method not found"},
                })
                .to_string(),
            ),
        }
    };
    let app = axum::Router::new().route("/mcp", post(answer));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    port
}

async fn assert_refused(
    expected: &str,
    reply: impl Fn(&Value) -> Response + Clone + Send + Sync + 'static,
) {
    let gateway = gateway_to(raw_pod(reply).await).await.unwrap();
    let message = recoverable_message(gateway.create(json!({"path": "/workspace/a"})).await);
    assert!(message.contains(expected), "{message}");
    // RMCP quotes the start of a reply it can't use, which here is the file.
    assert!(!message.contains("AAAA"), "{message}");
    assert!(message.chars().count() <= 2000, "{}", message.len());
    assert_eq!(gateway.stored_files(SESSION).await.unwrap(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_broken_http_replies_are_recoverable_and_store_nothing() {
    const LONG: usize = 1_000_000;
    let truncated = |_: &Value| json_response(format!("{{\"a\": \"{}", "A".repeat(LONG)));
    assert_refused("not a valid MCP message", truncated).await;
    assert_refused("not a valid MCP message", |_| json_response("")).await;
    let not_an_object = |id: &Value| json_response(result_body(id, json!("A".repeat(LONG))));
    assert_refused("read_bytes", not_an_object).await;
    let bad_gateway = |_: &Value| (StatusCode::BAD_GATEWAY, "A".repeat(LONG)).into_response();
    assert_refused("502", bad_gateway).await;
    let long_error = |id: &Value| {
        let error = json!({"code": -32603, "message": "disk error ".repeat(LONG / 10)});
        json_response(json!({"jsonrpc": "2.0", "id": id, "error": error}).to_string())
    };
    assert_refused("disk error", long_error).await;
}

/// A pod that ignores its own limit is cut off while its reply is being read.
#[tokio::test(flavor = "multi_thread")]
async fn nats_reply_over_the_raised_limit_is_refused() {
    let limit = harnx_fs_tools::SANDBOX_HTTP_MAX_BODY_BYTES;
    let expected = format!("maximum size of {limit} bytes");
    assert_refused(&expected, move |_| json_response(vec![b' '; limit + 1])).await;
}

/// Accepts OTLP/HTTP exports and keeps their undecoded bodies. Protobuf stores
/// strings verbatim, so a byte search finds them in any field.
async fn collector() -> (String, Arc<StdMutex<Vec<u8>>>) {
    let exported = Arc::new(StdMutex::new(Vec::new()));
    let sink = exported.clone();
    let keep = move |body: Bytes| async move { sink.lock().unwrap().extend_from_slice(&body) };
    let app = axum::Router::new().route("/v1/traces", post(keep));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (endpoint, exported)
}

struct Recorded {
    log: Vec<u8>,
    exported: Vec<u8>,
}

fn contains(haystack: &[u8], text: &str) -> bool {
    haystack
        .windows(text.len())
        .any(|window| window == text.as_bytes())
}

/// Log every record `settings` allows into a file. Logging is process-wide, so
/// a test may call this only once.
fn log_to_file(settings: LogSettings) -> (tempfile::TempDir, std::path::PathBuf) {
    harnx_core::require_nextest();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("gateway.log");
    init_with(LogSettings {
        level: log::LevelFilter::Trace,
        // Every target, so a payload logged outside RMCP is caught as well.
        filter: String::new(),
        dest: LogDest::File(log.clone()),
        ..settings
    })
    .unwrap();
    (dir, log)
}

/// Store the sentinel with RMCP logging at its most verbose and return what was
/// recorded. Once per test, like [`log_to_file`].
// qual:allow(unsafe) reason: "nextest runs each test in its own process, so env changes can't race"
async fn record(settings: LogSettings, otlp: Option<TelemetryOptions>) -> Recorded {
    let (_dir, log) = log_to_file(settings);
    let (endpoint, exported) = collector().await;
    let telemetry = otlp.map(|options| {
        // Nextest gives this test its own process.
        unsafe {
            std::env::set_var("OTEL_EXPORTER_OTLP_ENDPOINT", endpoint);
            std::env::set_var("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf");
            std::env::set_var("OTEL_BSP_SCHEDULE_DELAY", "50");
            std::env::set_var("RUST_LOG", "trace");
        }
        harnx_telemetry::init_telemetry_with_options("gateway-test", &options).unwrap()
    });

    let reply = read_reply(SENTINEL);
    let port = raw_pod(move |id| json_response(result_body(id, reply.clone()))).await;
    let gateway = gateway_to(port).await.unwrap();
    let args = json!({"path": "/workspace/sentinel.bin"});
    // Events are exported with the span they happened in, and the toolset
    // server runs every call in one.
    let call = gateway
        .create(args)
        .instrument(tracing::info_span!("sentinel-call"));
    let result = call.await.unwrap();
    assert_eq!(gateway.read_back(&result).await.unwrap().1, SENTINEL);
    // The connection's tasks hold the span, so it's exported once they end.
    drop(gateway);

    if let Some(telemetry) = telemetry {
        let started = Instant::now();
        while !contains(&exported.lock().unwrap(), "sentinel-call") {
            assert!(started.elapsed() < Duration::from_secs(60), "no export");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        telemetry.shutdown().await;
    }
    let exported = exported.lock().unwrap().clone();
    Recorded {
        log: std::fs::read(log).unwrap(),
        exported,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_gateway_log_without_otlp_omits_the_file() {
    let recorded = record(crate::log_settings(), None).await;
    assert!(!contains(&recorded.log, &STANDARD.encode(SENTINEL)));
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_gateway_log_and_trace_export_omit_the_file() {
    let recorded = record(crate::log_settings(), Some(crate::telemetry_options())).await;
    let encoded = STANDARD.encode(SENTINEL);
    assert!(!contains(&recorded.exported, &encoded));
    assert!(!contains(&recorded.log, &encoded));
}

fn nothing_excluded() -> LogSettings {
    LogSettings {
        exclude_targets: Vec::new(),
        ..crate::log_settings()
    }
}

/// Shows the two tests above would notice a payload that was logged.
#[tokio::test(flavor = "multi_thread")]
async fn nats_control_gateway_log_without_exclusions_shows_the_file() {
    let recorded = record(nothing_excluded(), None).await;
    assert!(contains(&recorded.log, &STANDARD.encode(SENTINEL)));
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_control_trace_export_without_exclusions_shows_the_file() {
    let recorded = record(nothing_excluded(), Some(TelemetryOptions::default())).await;
    assert!(contains(&recorded.exported, &STANDARD.encode(SENTINEL)));
}

/// Builds a reply from the request ID and the base64 file.
type Reply = fn(&Value, &str) -> Response;

/// RMCP quotes replies it can't use, and serde and base64 quote values they
/// can't convert. None of that may reach the agent or the log.
#[tokio::test(flavor = "multi_thread")]
async fn nats_unusable_replies_reveal_the_file_to_neither_caller_nor_log() {
    let (_dir, log) = log_to_file(crate::log_settings());
    let encoded = STANDARD.encode(SENTINEL);
    let replies: [(&str, Reply); 6] = [
        ("not a valid MCP message", |_, encoded| {
            json_response(format!("{{\"data_base64\": \"{encoded}"))
        }),
        ("not a valid MCP message", |id, encoded| {
            json_response(json!({"jsonrpc": encoded, "id": id, "result": {}}).to_string())
        }),
        ("HTTP 400", |_, encoded| {
            (StatusCode::BAD_REQUEST, encoded.to_string()).into_response()
        }),
        ("HTTP 500", |_, encoded| {
            (StatusCode::INTERNAL_SERVER_ERROR, encoded.to_string()).into_response()
        }),
        ("the reply could not be read", |_, encoded| {
            ([(header::CONTENT_TYPE, encoded)], "").into_response()
        }),
        ("Invalid base64 data", |id, encoded| {
            let fields = json!({"data_base64": format!("{encoded}!")});
            json_response(result_body(id, json!({"structuredContent": fields})))
        }),
    ];
    for (expected, reply) in replies {
        let payload = encoded.clone();
        let port = raw_pod(move |id| reply(id, &payload)).await;
        let gateway = gateway_to(port).await.unwrap();
        let message = recoverable_message(gateway.create(json!({"path": "/workspace/a"})).await);
        assert!(message.contains(expected), "{message}");
        assert!(!message.contains(&encoded[..8]), "{message}");
        assert_eq!(gateway.stored_files(SESSION).await.unwrap(), 0);
    }

    let mut reply = read_reply(SENTINEL);
    reply["_meta"] = json!({EXECUTION_CONTEXT_NAMESPACE: {"version": encoded}});
    let port = raw_pod(move |id| json_response(result_body(id, reply.clone()))).await;
    let gateway = gateway_to(port).await.unwrap();
    let args = json!({"path": "/workspace/a"});
    assert!(gateway.create(args).await.unwrap()["_meta"].is_null());

    let log = std::fs::read(log).unwrap();
    assert!(contains(&log, "dropped an unusable execution context"));
    assert!(!contains(&log, &encoded[..8]));
}
