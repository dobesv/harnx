//! MCP hosting acceptance: the common MCP stdio and MCP Streamable HTTP
//! paths of the spawned `harnx-openapi-tools` binary — discovery, invocation,
//! result projection, over-limit behavior, and clean shutdown.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use harnx_core::require_nextest;
use serde_json::{json, Value};
use tokio::process::Child as TokioChild;

use crate::common;
use crate::dispatch_recorder::{MockRecorder, PlannedResponse};
use crate::hosting::{free_tcp_port, McpStdioSession};

const BEARER: &str = "mcp-hosting-bearer";

fn hosting_args(base_url: &str) -> Vec<String> {
    vec![
        "--spec".to_string(),
        common::fixture_path("hosting.json")
            .to_string_lossy()
            .into_owned(),
        "--base-url".to_string(),
        base_url.to_string(),
        "--bearer-token".to_string(),
        BEARER.to_string(),
        // The mock API is a loopback destination: private destinations need
        // explicit operator permission.
        "--allow-destination".to_string(),
        "127.0.0.1".to_string(),
    ]
}

fn envelope_from_text(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|error| {
        panic!("MCP text content must be the raw envelope JSON ({error}): {text}")
    })
}

/// MCP stdio: initialize, discover all three tools of the hosting fixture,
/// invoke one against the mock API with the operator credential, and shut
/// down cleanly on stdin EOF.
#[tokio::test(flavor = "multi_thread")]
async fn mcp_stdio_discovers_invokes_and_shuts_down() -> Result<()> {
    require_nextest();
    let recorder = MockRecorder::spawn_http(Arc::new(|request| {
        let echoed: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
        PlannedResponse::json(
            "201",
            vec![("X-Request-Id", "mcp-1")],
            serde_json::to_vec(&json!({"echoed": echoed})).unwrap(),
        )
    }))
    .await;
    let mut session = McpStdioSession::spawn(&hosting_args(&recorder.url("")));

    let init = session.initialize().await?;
    assert_eq!(init["result"]["serverInfo"]["name"], "harnx-openapi-server");
    let tools = session.tools_list().await?;
    let mut names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        ["getBytes", "getText", "postBytes", "postEcho", "postText"],
        "{names:?}"
    );

    let reply = session
        .tools_call("postEcho", json!({"body": {"value": [1, 2, 3]}}))
        .await?;
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    let envelope = envelope_from_text(reply["result"]["content"][0]["text"].as_str().unwrap());
    assert_eq!(envelope["status"], 201);
    assert_eq!(envelope["body_encoding"], "json");
    assert_eq!(envelope["body"]["echoed"], json!({"value": [1, 2, 3]}));
    assert_eq!(
        envelope["headers"]["x-request-id"], "mcp-1",
        "sanitized response headers must survive the MCP projection"
    );

    let requests = recorder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].target, "/rest/hosting/echo");
    assert_eq!(
        requests[0].body,
        serde_json::to_vec(&json!({"value": [1,2,3]}))?
    );
    let authorization = format!("Bearer {BEARER}");
    assert_eq!(
        requests[0].header("Authorization"),
        Some(authorization.as_str())
    );

    session.shutdown().await
}

/// MCP stdio: a near-limit reply projects as a success envelope and an
/// over-limit reply becomes a bounded text-only preview (no session or
/// storage here, so nothing is retained).
#[tokio::test(flavor = "multi_thread")]
async fn mcp_stdio_projects_near_limit_replies_and_over_limit_previews() -> Result<()> {
    require_nextest();
    let recorder = MockRecorder::spawn_http(Arc::new(|_| {
        PlannedResponse::text("200", vec![], b"ack".to_vec())
    }))
    .await;
    let mut session = McpStdioSession::spawn(&hosting_args(&recorder.url("")));
    session.initialize().await?;

    // Near-limit escaped-text reply: under the projected result budget, so
    // it arrives as a normal success result. The budget counts the envelope
    // twice (compact text plus structured content) with the compact form
    // escaped again: ~108 KB projected for this body against 122,880 bytes.
    let body = escaped_text_body(45_000, 3_000);
    recorder.enqueue(PlannedResponse::text(
        "200",
        vec![],
        body.clone().into_bytes(),
    ));
    let reply = session.tools_call("getText", json!({})).await?;
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    let envelope = envelope_from_text(reply["result"]["content"][0]["text"].as_str().unwrap());
    assert_eq!(envelope["body_encoding"], "text");
    assert_eq!(envelope["body"].as_str().map(str::len), Some(48_000));

    // Over-limit reply: the projected envelope crosses the budget, so the
    // call returns a bounded preview instead of the envelope.
    let body = escaped_text_body(50_000, 7_000);
    recorder.enqueue(PlannedResponse::text(
        "200",
        vec![],
        body.clone().into_bytes(),
    ));
    let reply = session.tools_call("getText", json!({})).await?;
    assert_mcp_preview(&reply, "over-limit reply");
    session.shutdown().await
}

/// MCP Streamable HTTP: initialize, discover and invoke over the runner's
/// `--mcp-http` transport.
#[tokio::test(flavor = "multi_thread")]
async fn mcp_http_discovers_and_invokes_over_streamable_http() -> Result<()> {
    require_nextest();
    let recorder = MockRecorder::spawn_http(Arc::new(|_| {
        PlannedResponse::empty("204", vec![("X-Request-Id", "http-1")])
    }))
    .await;
    let mut child = spawn_mcp_http(&recorder.url("")).await?;

    let base = child.base.clone();
    let client = reqwest::Client::new();
    let (session_id, initialize) = post_jsonrpc(
        &client,
        &base,
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "hosting-test", "version": "1"}
            }
        }),
    )
    .await?;
    assert_eq!(
        initialize["result"]["serverInfo"]["name"],
        "harnx-openapi-server"
    );

    // notifications/initialized: 202 expected, no body to parse.
    post_jsonrpc(
        &client,
        &base,
        session_id.as_deref(),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    )
    .await?;

    let (_, list) = post_jsonrpc(
        &client,
        &base,
        session_id.as_deref(),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    )
    .await?;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect();
    assert_eq!(names.len(), 5, "{names:?}");

    let envelope = http_tools_call_envelope(
        &client,
        &base,
        session_id.as_deref(),
        json!({"name": "postEcho", "arguments": {"body": {"value": 7}}}),
    )
    .await?;
    assert_eq!(envelope["status"], 204);
    assert_eq!(envelope["body_encoding"], "empty");
    assert_eq!(envelope["body"], Value::Null);

    let requests = recorder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].target, "/rest/hosting/echo");
    assert_eq!(requests[0].body, serde_json::to_vec(&json!({"value": 7}))?);

    let _ = child.kill().await;
    Ok(())
}

/// A successful legacy tools/call over Streamable HTTP, returning the
/// reply's text-envelope projection. `params` is the tools/call params
/// object (tool name plus arguments).
async fn http_tools_call_envelope(
    client: &reqwest::Client,
    base: &str,
    session_id: Option<&str>,
    params: Value,
) -> Result<Value> {
    let (_, call) = post_jsonrpc(
        client,
        base,
        session_id,
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": params}),
    )
    .await?;
    assert_eq!(call["result"]["isError"], false, "{call}");
    Ok(envelope_from_text(
        call["result"]["content"][0]["text"].as_str().unwrap(),
    ))
}

/// A text body dominated by characters JSON escapes, sized for the
/// escaped-reply budget cases.
fn escaped_text_body(plain: usize, quotes: usize) -> String {
    format!("{}{}", "x".repeat(plain), "\"".repeat(quotes))
}

/// A spawned `--mcp-http` server, ready to answer JSON-RPC at `base`.
struct McpHttpServer {
    child: TokioChild,
    base: String,
}

/// Spawn `harnx-openapi-tools --mcp-http` against the mock API and wait for
/// its Streamable HTTP endpoint to answer.
async fn spawn_mcp_http(base_url: &str) -> Result<McpHttpServer> {
    let port = free_tcp_port().await;
    let mut args = hosting_args(base_url);
    args.extend([
        "--mcp-http".to_string(),
        "--host".to_string(),
        "127.0.0.1".to_string(),
        "--port".to_string(),
        port.to_string(),
    ]);
    let mut command = crate::hosting::mcp_http_command(&args);
    let child = command
        .spawn()
        .expect("spawn harnx-openapi-tools --mcp-http");
    let base = format!("http://127.0.0.1:{port}/mcp");
    wait_for_http(&base).await?;
    Ok(McpHttpServer { child, base })
}

impl McpHttpServer {
    async fn kill(&mut self) -> std::io::Result<()> {
        self.child.kill().await
    }
}

/// The MCP HTTP server logs its endpoint and serves only after the listener
/// is bound; poll the endpoint until the first request is answered.
async fn wait_for_http(base: &str) -> Result<()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        if reqwest::Client::new()
            .post(base)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .body("{}")
            .send()
            .await
            .is_ok()
        {
            return Ok(());
        }
        anyhow::ensure!(
            std::time::Instant::now() < deadline,
            "MCP HTTP server never started"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn post_jsonrpc(
    client: &reqwest::Client,
    base: &str,
    session_id: Option<&str>,
    request: Value,
) -> Result<(Option<String>, Value)> {
    let mut builder = client
        .post(base)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2024-11-05");
    if let Some(session_id) = session_id {
        builder = builder.header("Mcp-Session-Id", session_id);
    }
    let response = builder
        .json(&request)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .context("MCP HTTP request")?;
    let session_id = response
        .headers()
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .map(String::from);
    let status = response.status();
    let text = response.text().await.context("MCP HTTP body")?;
    if text.trim().is_empty() {
        anyhow::ensure!(
            status.as_u16() == 202,
            "unexpected MCP HTTP status {status}"
        );
        return Ok((session_id, Value::Null));
    }
    anyhow::ensure!(status.is_success(), "MCP HTTP status {status}: {text}");
    Ok((session_id, serde_json::from_str(&text)?))
}

/// MCP stdio request matrix: near-limit binary and escaped-text requests
/// reach the API, near-limit binary replies arrive as base64 envelopes, and
/// over-limit requests and replies return the small `limit_exceeded` error
/// doc — with an over-limit request never touching the API.
#[tokio::test(flavor = "multi_thread")]
async fn mcp_stdio_binary_request_reply_escaped_request_and_over_limit_errors() -> Result<()> {
    use base64::Engine as _;

    require_nextest();
    let recorder = MockRecorder::spawn_http(Arc::new(|_| {
        PlannedResponse::text("200", vec![], b"ack".to_vec())
    }))
    .await;
    let mut session = McpStdioSession::spawn(&hosting_args(&recorder.url("")));
    session.initialize().await?;

    // Near-limit binary request: 255,000 raw bytes just under the 256 KiB
    // inline upload budget (the upload cap binds before the 384 KiB argument
    // budget for base64 bodies), reaching the API byte-exact.
    let raw = vec![0x44u8; 255_000];
    let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
    let reply = session
        .tools_call(
            "postBytes",
            json!({"body": {"content_type": "application/octet-stream", "encoding": "base64", "base64": b64}}),
        )
        .await?;
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    let envelope = envelope_from_text(reply["result"]["content"][0]["text"].as_str().unwrap());
    assert_eq!(envelope["status"], 200);
    assert_eq!(
        recorder.requests().last().unwrap().body.len(),
        raw.len(),
        "near-limit binary request must reach the API byte-exact"
    );

    // Near-limit binary reply: 43,000 raw bytes project (base64) inside the
    // reply budget and decode byte-exact.
    let reply_bytes = vec![0x55u8; 43_000];
    recorder.enqueue(binary_response(reply_bytes.clone()));
    let reply = session.tools_call("getBytes", json!({})).await?;
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    let envelope = envelope_from_text(reply["result"]["content"][0]["text"].as_str().unwrap());
    assert_eq!(envelope["body_encoding"], "base64");
    let got = base64::engine::general_purpose::STANDARD
        .decode(envelope["body"].as_str().expect("base64 body"))?;
    assert_eq!(got, reply_bytes);

    // Near-limit escaped-text request: 62 KiB of NULs serialize just under
    // the argument budget and arrive raw at the API.
    let escaped = "\0".repeat(62 * 1024);
    let reply = session
        .tools_call(
            "postText",
            json!({"body": {"content_type": "text/plain", "encoding": "text", "text": escaped}}),
        )
        .await?;
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    assert_eq!(
        recorder.requests().last().unwrap().body,
        escaped.as_bytes(),
        "escaped-text request must arrive raw at the API"
    );

    // Over-limit escaped-text request: the serialized arguments exceed the
    // 384 KiB request budget; rejected before any HTTP traffic.
    let sent_before = recorder.request_count();
    let huge_escaped = "\0".repeat(80 * 1024);
    let reply = session
        .tools_call(
            "postText",
            json!({"body": {"content_type": "text/plain", "encoding": "text", "text": huge_escaped}}),
        )
        .await?;
    assert_mcp_over_limit(&reply, "over-limit escaped request", &[]);
    assert_eq!(
        recorder.request_count(),
        sent_before,
        "over-limit escaped request must never reach the API"
    );

    // Over-limit binary request: over the inline upload budget; rejected
    // before any HTTP traffic.
    let sent_before = recorder.request_count();
    let huge = base64::engine::general_purpose::STANDARD.encode(vec![0x66u8; 300_000]);
    let reply = session
        .tools_call(
            "postBytes",
            json!({"body": {"content_type": "application/octet-stream", "encoding": "base64", "base64": huge}}),
        )
        .await?;
    assert_mcp_over_limit(&reply, "over-limit request", &[huge[..128].to_string()]);
    assert_eq!(
        recorder.request_count(),
        sent_before,
        "over-limit request must never reach the API"
    );

    // Over-limit binary reply: over the binary download budget, so still the
    // small error doc with no payload echo (only decoded results between the
    // reply cap and the download budget become previews).
    let big = vec![0x77u8; 100_000];
    let b64_big = base64::engine::general_purpose::STANDARD.encode(&big);
    recorder.enqueue(binary_response(big));
    let reply = session.tools_call("getBytes", json!({})).await?;
    assert_mcp_over_limit(
        &reply,
        "over-limit binary reply",
        &[b64_big[..128].to_string()],
    );

    session.shutdown().await
}

/// The `harnx:structured_result` capability negotiates the dual projection:
/// the envelope itself in `structuredContent` plus its compact JSON as the
/// text content block. Legacy calls on the same session keep the plain
/// pretty-printed text projection.
#[tokio::test(flavor = "multi_thread")]
async fn mcp_stdio_structured_result_projects_envelope_and_compact_text() -> Result<()> {
    use base64::Engine as _;

    require_nextest();
    let recorder = MockRecorder::spawn_http(Arc::new(|_| {
        PlannedResponse::text("200", vec![], b"ack".to_vec())
    }))
    .await;
    let mut session = McpStdioSession::spawn(&hosting_args(&recorder.url("")));
    session.initialize().await?;

    // Structured mode, near-limit binary reply: both projections of the same
    // envelope stay inside the reply budget.
    let reply_bytes = vec![0x88u8; 43_000];
    recorder.enqueue(binary_response(reply_bytes.clone()));
    let reply = session
        .tools_call_with_meta(
            "getBytes",
            json!({}),
            json!({"harnx:structured_result": true}),
        )
        .await?;
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    let structured = reply["result"]
        .get("structuredContent")
        .expect("structuredContent must be present when the capability is sent");
    assert_eq!(structured["body_encoding"], "base64");
    let got = base64::engine::general_purpose::STANDARD
        .decode(structured["body"].as_str().expect("base64 body"))?;
    assert_eq!(
        got, reply_bytes,
        "structuredContent body must decode byte-exact"
    );
    let text = reply["result"]["content"][0]["text"]
        .as_str()
        .expect("text block");
    assert!(
        !text.contains('\n'),
        "the structured text projection must be compact: {text:?}"
    );
    assert_eq!(
        envelope_from_text(text),
        *structured,
        "compact text and structuredContent must be the same envelope"
    );

    // Legacy projection on the same session: no structuredContent, pretty text.
    let reply_bytes = vec![0x99u8; 43_000];
    recorder.enqueue(binary_response(reply_bytes.clone()));
    let reply = session.tools_call("getBytes", json!({})).await?;
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    assert!(
        reply["result"].get("structuredContent").is_none(),
        "a legacy call must not receive structuredContent: {reply}"
    );
    let text = reply["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains('\n'),
        "legacy text projection is pretty-printed"
    );
    let envelope = envelope_from_text(text);
    assert_eq!(envelope["body_encoding"], "base64");

    // Over-limit binary reply under the structured capability: over the
    // download budget, so the documented error doc in either projection.
    let big = vec![0xA0u8; 100_000];
    recorder.enqueue(binary_response(big));
    let reply = session
        .tools_call_with_meta(
            "getBytes",
            json!({}),
            json!({"harnx:structured_result": true}),
        )
        .await?;
    assert_mcp_over_limit(&reply, "structured over-limit reply", &[]);

    session.shutdown().await
}

/// MCP Streamable HTTP projects near-limit replies as success envelopes and
/// over-limit replies as bounded text-only previews, alongside the
/// structured-result projection for near-limit replies.
#[tokio::test(flavor = "multi_thread")]
async fn mcp_http_projects_near_limit_and_over_limit_results() -> Result<()> {
    require_nextest();
    let recorder = MockRecorder::spawn_http(Arc::new(|_| {
        PlannedResponse::text("200", vec![], b"ack".to_vec())
    }))
    .await;
    let mut child = spawn_mcp_http(&recorder.url("")).await?;
    let base = child.base.clone();
    let client = reqwest::Client::new();

    // Legacy session: near-limit escaped-text reply arrives as a success
    // envelope; the over-limit reply is the small error doc.
    let (session_id, _) = http_initialize(&client, &base).await?;
    let body = escaped_text_body(45_000, 3_000);
    recorder.enqueue(PlannedResponse::text(
        "200",
        vec![],
        body.clone().into_bytes(),
    ));
    let envelope = http_tools_call_envelope(
        &client,
        &base,
        session_id.as_deref(),
        json!({"name": "getText", "arguments": {}}),
    )
    .await?;
    assert_eq!(envelope["body_encoding"], "text");
    assert_eq!(envelope["body"].as_str().map(str::len), Some(48_000));

    let body = escaped_text_body(50_000, 7_000);
    recorder.enqueue(PlannedResponse::text(
        "200",
        vec![],
        body.clone().into_bytes(),
    ));
    let (_, call) = post_jsonrpc(
        &client,
        &base,
        session_id.as_deref(),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "getText", "arguments": {}}}),
    )
    .await?;
    assert_mcp_preview(&call, "HTTP over-limit reply");

    // Structured session: the near-limit binary reply arrives as the dual
    // structuredContent + compact text projection.
    let (structured_id, _) = http_initialize(&client, &base).await?;
    let reply_bytes = vec![0xB7u8; 43_000];
    recorder.enqueue(binary_response(reply_bytes.clone()));
    let (_, call) = post_jsonrpc(
        &client,
        &base,
        structured_id.as_deref(),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "getBytes", "arguments": {}, "_meta": {"harnx:structured_result": true}}}),
    )
    .await?;
    assert_eq!(call["result"]["isError"], false, "{call}");
    let structured = call["result"]
        .get("structuredContent")
        .expect("structuredContent over HTTP");
    assert_eq!(structured["body_encoding"], "base64");
    let text = call["result"]["content"][0]["text"].as_str().unwrap();
    assert!(!text.contains('\n'), "compact text projection: {text:?}");
    assert_eq!(envelope_from_text(text), *structured);

    let _ = child.kill().await;
    Ok(())
}

/// A mock `application/octet-stream` response.
fn binary_response(body: Vec<u8>) -> PlannedResponse {
    PlannedResponse::Http {
        status: "200".to_string(),
        headers: vec![(
            "Content-Type".to_string(),
            "application/octet-stream".to_string(),
        )],
        body,
    }
}

/// Assert an MCP tools/call reply is the bounded preview of an over-limit
/// result: a successful, text-only result (never `structuredContent`) that
/// starts with the limit notice and fits the 122,880-byte default cap.
fn assert_mcp_preview(reply: &Value, context: &str) {
    let result = &reply["result"];
    let size = result.to_string().len();
    assert_eq!(
        result["isError"], false,
        "{context}: preview is not an error ({size} bytes)"
    );
    assert!(
        result.get("structuredContent").is_none(),
        "{context}: the preview must be text only"
    );
    let content = result["content"].as_array().expect("content blocks");
    assert_eq!(content.len(), 1, "{context}: one text block");
    let text = content[0]["text"].as_str().expect("preview text");
    assert!(
        text.starts_with("[Result exceeded the 122880-byte result limit"),
        "{context}: notice first: {}",
        &text[..text.len().min(200)]
    );
    assert!(
        size <= 122_880,
        "{context}: preview is bounded, {size} bytes"
    );
}

/// Assert an MCP tools/call reply is the documented over-limit error: an
/// `isError` result whose text is the JSON error doc, small and without any
/// raw payload echo.
fn assert_mcp_over_limit(reply: &Value, context: &str, forbidden: &[String]) {
    assert_eq!(
        reply["result"]["isError"], true,
        "{context}: expected an error result: {reply}"
    );
    let text = reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("{context}: error text block missing: {reply}"));
    let error: Value = serde_json::from_str(text)
        .unwrap_or_else(|_| panic!("{context}: error doc must be JSON: {text}"));
    assert_eq!(error["error"]["kind"], "limit_exceeded", "{text}");
    assert!(
        text.len() < 4096,
        "{context}: error must stay small, {} bytes",
        text.len()
    );
    for needle in forbidden {
        assert!(
            !text.contains(needle.as_str()),
            "{context}: error must not echo raw payload content"
        );
    }
}

/// One MCP HTTP initialize round trip, returning the session id.
async fn http_initialize(client: &reqwest::Client, base: &str) -> Result<(Option<String>, Value)> {
    let (session_id, init) = post_jsonrpc(
        client,
        base,
        None,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "hosting-test", "version": "1"}
            }
        }),
    )
    .await?;
    let notification = post_jsonrpc(
        client,
        base,
        session_id.as_deref(),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    )
    .await?;
    anyhow::ensure!(notification.1 == Value::Null, "notification must 202");
    Ok((session_id, init))
}
