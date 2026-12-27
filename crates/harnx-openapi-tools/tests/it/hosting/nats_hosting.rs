//! Real stock-broker NATS acceptance: the spawned `harnx-openapi-tools`
//! binary registers the pinned 630-operation Jira catalog under the stock
//! 1 MiB `max_payload`, serves worker-shaped invocations against a mock API,
//! refreshes its registration, and shuts down gracefully on SIGTERM.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use harnx_core::instance::ServerScope;
use harnx_core::json_schema::JsonSchema;
use harnx_core::require_nextest;
use harnx_toolset::{ReplayAttempt, ToolErrorPayload, ToolReply};
use serde_json::{json, Value};
use tokio::sync::Notify;

use crate::common;
use crate::dispatch_recorder::{MockRecorder, PlannedResponse};
use crate::hosting::{
    call_tool, call_tool_request, call_tool_request_with_identity, decode_registration,
    spawn_nats_server, tool_request, wait_for_registration, ServerProcess, STOCK_MAX_PAYLOAD,
};

const BEARER: &str = "hosting-acceptance-bearer";

fn jira_server_args(base_url: &str, extra: &[&str]) -> Vec<String> {
    let mut args = vec![
        "--spec".to_string(),
        common::fixture_path("jira-swagger-v3.json")
            .to_string_lossy()
            .into_owned(),
        "--base-url".to_string(),
        base_url.to_string(),
        "--bearer-token".to_string(),
        BEARER.to_string(),
        // The mock API (or the registration test's closed port) is a loopback
        // destination: private destinations need explicit operator permission.
        "--allow-destination".to_string(),
        "127.0.0.1".to_string(),
    ];
    args.extend(extra.iter().map(|a| a.to_string()));
    args
}

async fn connect(url: &str) -> async_nats::Client {
    async_nats::ConnectOptions::new()
        .connect(url)
        .await
        .expect("connect test client")
}

/// The pinned Jira catalog registers in full on a stock 1 MiB broker, the
/// registration value decodes for a worker, every discovered declaration
/// converts through the same core schema conversion the worker applies, and
/// every `<server>_<raw>` model name fits the 64-character limit.
#[tokio::test(flavor = "multi_thread")]
async fn nats_registration_holds_the_pinned_jira_catalog_under_stock_payload() -> Result<()> {
    require_nextest();
    // Never contacted during registration: a closed port proves startup does
    // not touch the API before the first invocation.
    let broker = spawn_nats_server().await?;
    let args = jira_server_args("http://127.0.0.1:9", &[]);
    let server = ServerProcess::spawn_nats(broker.url(), &args);
    let client = connect(broker.url()).await;

    let (bytes, _revision) = wait_for_registration(&client, &server).await?;
    assert!(
        bytes.len() < STOCK_MAX_PAYLOAD,
        "registration {} bytes must stay under the stock 1 MiB max_payload",
        bytes.len()
    );
    let registration = decode_registration(&bytes);
    assert_eq!(registration.server, "openapi");
    assert_eq!(
        registration.schema_version,
        harnx_toolset_server::TOOL_SCHEMA_VERSION
    );
    assert_eq!(
        registration.tools.len(),
        630,
        "every fixture operation registers"
    );

    let mut names = std::collections::BTreeSet::new();
    for tool in &registration.tools {
        let name = tool.name.as_str();
        assert!(
            name.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
            "raw name {name} must be a model-safe identifier"
        );
        assert!(
            format!("{}_{}", registration.server, name).len() <= 64,
            "openapi_{name} exceeds the 64-character model-name limit"
        );
        assert!(names.insert(name.to_string()), "duplicate tool name {name}");
        // The worker-side conversion seam: the same from_tool_schema call the
        // provider runs on every discovered declaration.
        JsonSchema::from_tool_schema(tool.input_schema.clone())
            .map_err(|error| anyhow::anyhow!("tool {name} must convert for the worker: {error}"))?;
    }
    Ok(())
}

/// Representative invocations through the real NATS hosting path against a
/// real loopback HTTP API: exact wire method/path, operator credentials
/// applied, structured result envelope, and recoverable upstream errors.
#[tokio::test(flavor = "multi_thread")]
async fn nats_invokes_representative_jira_requests_through_the_mock_api() -> Result<()> {
    require_nextest();
    let recorder = MockRecorder::spawn_http(Arc::new(|request| {
        PlannedResponse::json(
            "200",
            vec![],
            serde_json::to_vec(&json!({"ok": true, "echo": request.target})).unwrap(),
        )
    }))
    .await;
    let broker = spawn_nats_server().await?;
    let args = jira_server_args(&recorder.url(""), &[]);
    let server = ServerProcess::spawn_nats(broker.url(), &args);
    let client = connect(broker.url()).await;
    wait_for_registration(&client, &server).await?;

    // getCurrentUser: GET /rest/api/3/myself with the operator's bearer token.
    let reply = call_tool(&client, &server, "getCurrentUser", json!({})).await?;
    let envelope = reply.result.expect("getCurrentUser must succeed");
    assert_eq!(envelope["status"], 200);
    assert_eq!(envelope["body_encoding"], "json");
    assert_eq!(envelope["body"]["ok"], true);
    let requests = recorder.requests();
    assert_eq!(requests.len(), 1, "one upstream request: {requests:?}");
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].target, "/rest/api/3/myself");
    let authorization = format!("Bearer {BEARER}");
    assert_eq!(
        requests[0].header("Authorization"),
        Some(authorization.as_str())
    );

    // getIssue: path substitution survives the configured base URL.
    let reply = call_tool(
        &client,
        &server,
        "getIssue",
        json!({"path": {"issueIdOrKey": "PROJ-1"}}),
    )
    .await?;
    let envelope = reply.result.expect("getIssue must succeed");
    assert_eq!(envelope["status"], 200);
    let requests = recorder.requests();
    assert_eq!(requests[1].target, "/rest/api/3/issue/PROJ-1");
    assert_eq!(
        requests[1].header("Authorization"),
        Some(authorization.as_str()),
        "every call carries the operator credential"
    );

    // An upstream 404 is a recoverable error payload, never a success.
    recorder.enqueue(PlannedResponse::text(
        "404",
        vec![("X-Request-Id", "req-1")],
        b"no such issue".to_vec(),
    ));
    let reply = call_tool(
        &client,
        &server,
        "getIssue",
        json!({"path": {"issueIdOrKey": "PROJ-2"}}),
    )
    .await?;
    match reply.result {
        Err(ToolErrorPayload::Recoverable(message)) => {
            let error: Value = serde_json::from_str(&message).with_context(|| {
                format!("recoverable error must be the JSON error doc: {message}")
            })?;
            assert_eq!(error["error"]["kind"], "http_error");
            assert_eq!(error["error"]["status"], 404);
        }
        other => panic!("upstream 404 must be a recoverable error, got {other:?}"),
    }
    Ok(())
}

/// A replacement host must refuse replay even when the original tool advertises
/// safe-read hints. This is separate from the dispatcher's internal 401 refresh.
#[tokio::test(flavor = "multi_thread")]
async fn nats_host_refuses_replay_for_hinted_read_without_second_api_request() -> Result<()> {
    require_nextest();
    let release_response = Arc::new(Notify::new());
    let recorder = MockRecorder::spawn_http(Arc::new(|_| {
        PlannedResponse::json("200", vec![], br#"{"ok":true}"#.to_vec())
    }))
    .await;
    recorder.enqueue(PlannedResponse::WaitForRelease(Arc::clone(
        &release_response,
    )));

    let broker = spawn_nats_server().await?;
    let args = vec![
        "--spec".to_string(),
        common::fixture_path("oas3.json")
            .to_string_lossy()
            .into_owned(),
        "--base-url".to_string(),
        recorder.url("/api"),
        "--allow-destination".to_string(),
        "127.0.0.1".to_string(),
    ];
    let scope = ServerScope::new();
    let mut original_server =
        ServerProcess::spawn_nats_in_scope(broker.url(), &args, scope.clone());
    let client = connect(broker.url()).await;
    let (bytes, original_revision) = wait_for_registration(&client, &original_server).await?;
    let registration = decode_registration(&bytes);
    let read = registration
        .tools
        .iter()
        .find(|tool| tool.name == "listThings")
        .context("GET listThings registration")?;
    assert!(read.read_only_hint, "GET should be advertised as read-only");
    assert!(
        read.idempotent_hint,
        "GET should be advertised as idempotent"
    );

    let identity_token = original_server.identity_token();
    let original_request = tool_request("listThings", json!({}));
    let first_call = tokio::spawn({
        let client = client.clone();
        let scope = scope.clone();
        let identity_token = identity_token.clone();
        let request = original_request.clone();
        async move { call_tool_request_with_identity(&client, &scope, &identity_token, request).await }
    });
    tokio::time::timeout(Duration::from_secs(10), async {
        while recorder.request_count() != 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .context("initial GET did not reach the mock API")?;

    original_server.child.kill().await?;
    let replacement_server = ServerProcess::spawn_nats_in_scope(broker.url(), &args, scope.clone());
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if crate::hosting::registration_revision(&client, &replacement_server)
                .await
                .ok()
                .flatten()
                .is_some_and(|revision| revision > original_revision)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .context("replacement server did not publish its registration")?;

    let mut replay = original_request;
    replay.replay = Some(ReplayAttempt {
        attempt: 1,
        requested_by: "replacement-worker".to_string(),
    });
    let reply = call_tool_request(&client, &replacement_server, replay).await?;
    match reply.result {
        Err(ToolErrorPayload::Recoverable(message)) => assert!(
            message.contains("this tool cannot replay the operation"),
            "unexpected replay refusal: {message}"
        ),
        other => panic!("host replay must be refused, got {other:?}"),
    }
    assert_eq!(
        recorder.request_count(),
        1,
        "host recovery must not send a second API request"
    );

    release_response.notify_one();
    first_call.abort();
    let _ = first_call.await;
    Ok(())
}

/// Registration renewal advances the KV revision within the runner's 30 s
/// refresh interval, then SIGTERM shuts the server down cleanly while the
/// registration stays for TTL expiry.
// qual:allow(complexity, unsafe) reason: "libc::kill is the only way to deliver SIGTERM to the spawned server; mirrors nats_worker_sigterm_e2e.rs"
#[tokio::test(flavor = "multi_thread")]
async fn nats_refresh_advances_and_sigterm_shuts_down_cleanly() -> Result<()> {
    require_nextest();
    let broker = spawn_nats_server().await?;
    let args = jira_server_args("http://127.0.0.1:9", &[]);
    let server = ServerProcess::spawn_nats(broker.url(), &args);
    let client = connect(broker.url()).await;

    let (_, first) = wait_for_registration(&client, &server).await?;
    // The runner refreshes every 30 s; allow slack for a contended runner.
    let deadline = std::time::Instant::now() + Duration::from_secs(50);
    let refreshed = loop {
        let current = crate::hosting::registration_revision(&client, &server)
            .await?
            .expect("registration revision");
        if current > first {
            break current;
        }
        anyhow::ensure!(
            std::time::Instant::now() < deadline,
            "registration revision never advanced past {first}; stderr: {}",
            server.stderr()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    assert!(refreshed > first);

    #[cfg(unix)]
    {
        let mut server = server;
        // Graceful shutdown on SIGTERM: the runner's NATS lifecycle cancels
        // registration cleanly and the process exits zero.
        let pid = server.child.id().expect("server pid");
        let killed = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        assert_eq!(killed, 0, "failed to SIGTERM the server");
        let status = tokio::time::timeout(Duration::from_secs(15), server.child.wait())
            .await
            .context("server did not exit after SIGTERM")??;
        assert!(
            status.success(),
            "graceful shutdown exit {status}; stderr: {}",
            server.stderr()
        );

        // Default policy retains the registration for TTL expiry.
        let retained = crate::hosting::registration_revision(&client, &server)
            .await?
            .expect("registration must survive a replica shutdown");
        assert!(retained >= refreshed);
    }
    Ok(())
}

/// Shared setup for the hosted byte-matrix tests: a mock API that
/// acknowledges uploads, a real local broker (returned so its handle, whose
/// drop kills the broker, outlives the test), a registered spawned server,
/// and a connected worker client.
async fn nats_matrix_setup() -> Result<(
    MockRecorder,
    harnx_test_bins::NatsServerHandle,
    ServerProcess,
    async_nats::Client,
)> {
    nats_matrix_setup_with(&[]).await
}

async fn nats_matrix_setup_with(
    extra: &[&str],
) -> Result<(
    MockRecorder,
    harnx_test_bins::NatsServerHandle,
    ServerProcess,
    async_nats::Client,
)> {
    let recorder = MockRecorder::spawn_http(Arc::new(|request| {
        let body = format!("ack {} bytes", request.body.len());
        PlannedResponse::text("200", vec![], body.into_bytes())
    }))
    .await;
    let broker = spawn_nats_server().await?;
    let spec = common::fixture_path("hosting.json")
        .to_string_lossy()
        .into_owned();
    let mut args = vec![
        "--spec".to_string(),
        spec,
        "--base-url".to_string(),
        recorder.url(""),
        "--bearer-token".to_string(),
        BEARER.to_string(),
        "--allow-destination".to_string(),
        "127.0.0.1".to_string(),
    ];
    args.extend(extra.iter().map(|arg| arg.to_string()));
    let server = ServerProcess::spawn_nats(broker.url(), &args);
    let client = connect(broker.url()).await;
    wait_for_registration(&client, &server).await?;
    Ok((recorder, broker, server, client))
}

/// Near-limit round trips on the real broker, every message below its 1 MiB
/// cap: a near-limit base64 request round-trips against a near-limit base64
/// reply, a near-limit escaped-text request reaches the API raw, and
/// near-limit escaped-text and base64 replies arrive as success envelopes.
#[tokio::test(flavor = "multi_thread")]
async fn nats_near_limit_round_trips_stay_under_the_broker_cap() -> Result<()> {
    use base64::Engine as _;

    require_nextest();
    let (recorder, _broker, server, client) = nats_matrix_setup().await?;

    // Near-limit base64 request against a near-limit base64 reply: the
    // decoded HTTP body sits just under the dispatcher's 256 KiB upload
    // budget and the serialized arguments just under the 384 KiB argument
    // budget, both well below the broker's 1 MiB request cap; the mock's
    // 43,000-byte octet-stream reply projects well inside the reply budget.
    let raw = vec![0xABu8; 260_000];
    let b64 = base64::engine::general_purpose::STANDARD.encode(&raw);
    let near_request = json!({
        "body": {"content_type": "application/octet-stream", "encoding": "base64", "base64": b64}
    });
    assert!(serde_json::to_vec(&near_request)?.len() < 384 * 1024);
    let reply_bytes = vec![0x11u8; 43_000];
    recorder.enqueue(binary_response(reply_bytes.clone()));
    let reply = call_tool(&client, &server, "postBytes", near_request).await?;
    let envelope = reply.result.expect("near-limit request must succeed");
    assert_eq!(envelope["status"], 200);
    assert_eq!(
        envelope["body_encoding"], "base64",
        "binary reply, not a text ack"
    );
    let got = base64::engine::general_purpose::STANDARD
        .decode(envelope["body"].as_str().expect("base64 body"))?;
    assert_eq!(got, reply_bytes, "base64 reply must decode byte-exact");
    assert_eq!(recorder.requests().last().unwrap().body.len(), raw.len());

    // Near-limit escaped-text request: 62 KiB of NULs serialize (as
    // \\u0000) just under the 384 KiB argument budget while the raw bytes
    // reach the API unchanged.
    let escaped = "\0".repeat(62 * 1024);
    let near_text_request = json!({
        "body": {"content_type": "text/plain", "encoding": "text", "text": escaped}
    });
    assert!(serde_json::to_vec(&near_text_request)?.len() < 384 * 1024);
    let reply = call_tool(&client, &server, "postText", near_text_request).await?;
    let envelope = reply
        .result
        .expect("near-limit escaped request must succeed");
    assert_eq!(envelope["status"], 200);
    assert_eq!(
        recorder.requests().last().unwrap().body,
        escaped.as_bytes(),
        "escaped-text request must arrive raw at the API"
    );

    // Near-limit escaped-text reply: body dominated by characters JSON
    // escapes. The result budget counts the envelope twice (compact text plus
    // structured content) with the compact form escaped again, so ~108 KB of
    // projection for this body sits under the 122,880-byte budget.
    recorder.enqueue(PlannedResponse::text(
        "200",
        vec![],
        escaped_text_body(45_000, 3_000).into_bytes(),
    ));
    let reply = call_tool(&client, &server, "getText", json!({})).await?;
    let envelope = reply.result.expect("near-limit reply must succeed");
    assert_eq!(envelope["body_encoding"], "text");
    assert_eq!(envelope["body"].as_str().map(str::len), Some(48_000));

    // Near-limit binary reply on a reply-only tool: 43,000 raw bytes project
    // (base64) inside the reply budget and decode byte-exact.
    let reply_bytes = vec![0x22u8; 43_000];
    recorder.enqueue(binary_response(reply_bytes.clone()));
    let reply = call_tool(&client, &server, "getBytes", json!({})).await?;
    let envelope = reply.result.expect("near-limit binary reply must succeed");
    assert_eq!(envelope["body_encoding"], "base64");
    let got = base64::engine::general_purpose::STANDARD
        .decode(envelope["body"].as_str().expect("base64 body"))?;
    assert_eq!(got, reply_bytes);
    Ok(())
}

/// Over-limit requests and replies on the real broker: a base64 request and
/// an escaped-text request just over the 384 KiB argument budget (still far
/// below the broker's 1 MiB cap) return the documented small `limit_exceeded`
/// recoverable error without ever reaching the API, and over-limit
/// escaped-text replies become bounded text-only previews while base64
/// replies over the binary download budget still fail small.
#[tokio::test(flavor = "multi_thread")]
async fn nats_over_limit_requests_fail_small_and_replies_preview() -> Result<()> {
    use base64::Engine as _;

    require_nextest();
    let (recorder, _broker, server, client) = nats_matrix_setup().await?;

    // Over-limit binary request: just over the argument budget, still below
    // the broker cap, rejected before any HTTP traffic.
    let sent_before = recorder.request_count();
    let huge = base64::engine::general_purpose::STANDARD.encode(vec![0xCDu8; 300_000]);
    let over_request = json!({
        "body": {"content_type": "application/octet-stream", "encoding": "base64", "base64": huge}
    });
    assert!(serde_json::to_vec(&over_request)?.len() > 384 * 1024);
    let reply = call_tool(&client, &server, "postBytes", over_request).await?;
    assert_over_limit(reply, "over-limit request", &[huge[..256].to_string()]);
    assert_eq!(
        recorder.request_count(),
        sent_before,
        "over-limit request must never reach the API"
    );

    // Over-limit escaped-text request: 68 KiB of NULs cross the argument
    // budget; still no HTTP traffic for it.
    let sent_before = recorder.request_count();
    let over_escaped = "\0".repeat(68 * 1024);
    let over_text_request = json!({
        "body": {"content_type": "text/plain", "encoding": "text", "text": over_escaped}
    });
    assert!(serde_json::to_vec(&over_text_request)?.len() > 384 * 1024);
    let reply = call_tool(&client, &server, "postText", over_text_request).await?;
    assert_over_limit(reply, "over-limit escaped request", &[]);
    assert_eq!(
        recorder.request_count(),
        sent_before,
        "over-limit escaped request must never reach the API"
    );

    // Over-limit escaped-text reply: escapes push the projected envelope
    // over the result budget; the reply is a bounded preview. No session on
    // the request, so nothing is retained.
    recorder.enqueue(PlannedResponse::text(
        "200",
        vec![],
        escaped_text_body(50_000, 7_000).into_bytes(),
    ));
    let reply = call_tool(&client, &server, "getText", json!({})).await?;
    assert_preview(reply, "over-limit reply");

    // Over-limit binary reply: over the binary download budget, so still the
    // small error with no payload echo.
    let big = vec![0x33u8; 100_000];
    let b64_big = base64::engine::general_purpose::STANDARD.encode(&big);
    recorder.enqueue(binary_response(big));
    let reply = call_tool(&client, &server, "getBytes", json!({})).await?;
    assert_over_limit(
        reply,
        "over-limit binary reply",
        &[b64_big[..128].to_string()],
    );
    Ok(())
}

/// End to end through the spawned binary: the NATS runner hands the
/// dispatcher JetStream, so an oversized reply for a request with a parent
/// session is retained and its `cid:` reads back with `attachment_read`.
#[tokio::test(flavor = "multi_thread")]
async fn nats_oversized_reply_is_retained_for_the_parent_session() -> Result<()> {
    require_nextest();
    let (recorder, _broker, server, client) = nats_matrix_setup().await?;
    // The server outlines the reply in its own process, under a wall-clock limit
    // this test can't raise. Few long items reach the result cap with a tenth of
    // the JSON values that many short ones need, so a loaded machine has time.
    let items: Vec<Value> = (0..200)
        .map(|id| json!({"id": id, "note": format!("item {id:05} {}", "n".repeat(900))}))
        .collect();
    let body = json!({"items": items});
    recorder.enqueue(PlannedResponse::json(
        "200",
        vec![],
        serde_json::to_vec(&body)?,
    ));
    let sent_before = recorder.request_count();
    let mut request = tool_request("getText", json!({}));
    request.parent_agent = Some("pantheon/tester".into());
    request.parent_local_session_id = Some("nat123".into());
    let reply = call_tool_request(&client, &server, request).await?;
    assert_eq!(recorder.request_count(), sent_before + 1);
    let text = assert_preview(reply, "retained reply");
    assert!(text.contains("\"items\": array[200]"), "{}", &text[..600]);
    let url = text
        .split_whitespace()
        .find(|word| word.starts_with("cid:media:"))
        .with_context(|| format!("retained original named: {}", &text[..400]))?
        .trim_end_matches(['.', ',', ')', ']', ';'])
        .to_owned();

    let js = async_nats::jetstream::new(client.clone());
    let read = harnx_attachment_tools::handlers::attachment_read(
        &js,
        serde_json::from_value(json!({"url": url, "select": "/body/items/42"}))?,
        harnx_attachment_tools::ResultStyle::Script,
    )
    .await?;
    let read = serde_json::to_value(read)?;
    let selected = read["structuredContent"]["text"].as_str().context("text")?;
    assert_eq!(serde_json::from_str::<Value>(selected)?, body["items"][42]);
    Ok(())
}

/// Result patches in the real server: the retained preview has only projected
/// fields, and a failed patch withholds the result and warns the operator.
#[tokio::test(flavor = "multi_thread")]
async fn nats_result_patch_projects_retained_replies_and_warns_on_failure() -> Result<()> {
    const SENTINEL: &str = "private-cookie-5d21";
    const PATCH_TEXT: &str = "patch-text-marker-83f0";
    require_nextest();
    let failing =
        format!("if .name == \"postEcho\" then error(\"{PATCH_TEXT} \\(.body)\") else . end");
    let (recorder, _broker, server, client) = nats_matrix_setup_with(&[
        "--name",
        "eventsapi",
        "--tool-result-patch",
        "if .name == \"getText\" then .headers = {} | .body |= map({status, rule}) else . end",
        "--tool-result-patch",
        &failing,
    ])
    .await?;
    // Few long items, so the server's outline fits its wall-clock limit.
    let events: Vec<Value> = (0..200)
        .map(|id| json!({"status": id, "rule": "r".repeat(900), "cookie": SENTINEL}))
        .collect();
    let response = PlannedResponse::json("200", vec![], json!(events).to_string());
    recorder.enqueue(response.clone());
    let mut request = tool_request("getText", json!({}));
    request.parent_agent = Some("pantheon/tester".into());
    request.parent_local_session_id = Some("nat123".into());
    let reply = call_tool_request(&client, &server, request).await?;
    let text = assert_preview(reply, "patched reply");
    assert!(!text.contains(SENTINEL));
    assert!(text.contains("cid:media:"), "{}", &text[..400]);

    recorder.enqueue(response);
    let reply = call_tool(&client, &server, "postEcho", json!({"body": {}})).await?;
    let Err(ToolErrorPayload::Recoverable(message)) = reply.result else {
        anyhow::bail!("expected a recoverable patch failure");
    };
    let error: Value = serde_json::from_str(&message)?;
    assert_eq!(error["error"]["kind"], "patch_error", "{message}");
    assert_eq!(error["error"]["status"], 200, "{message}");
    assert!(!message.contains(SENTINEL) && !message.contains(PATCH_TEXT));

    // Absence means something only once the warning has arrived.
    let warning = "API server 'eventsapi': upstream call completed with HTTP 200";
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !server.stderr().contains(warning) {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "no patch warning on stderr: {}",
            server.stderr()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let stderr = server.stderr();
    let line = stderr.lines().find(|line| line.contains(warning)).unwrap();
    assert!(line.contains("WARN"), "{line}");
    assert!(line.contains("--tool-result-patch patch 2 of 2"), "{line}");
    assert!(!line.contains("postEcho"), "{line}");
    assert!(!stderr.contains(SENTINEL), "{stderr}");
    assert!(!stderr.contains(PATCH_TEXT), "{stderr}");
    Ok(())
}

/// A failed call patch in the real server: the agent gets the reason, the
/// operator gets a warning, neither quotes the arguments or the patch, and
/// the API is never contacted.
#[tokio::test(flavor = "multi_thread")]
async fn nats_call_patch_failure_warns_without_calling_the_api() -> Result<()> {
    const SENTINEL: &str = "private-host-71c4";
    const PATCH_TEXT: &str = "patch-text-marker-2e6b";
    require_nextest();
    let failing =
        format!("if .name == \"postEcho\" then error(\"{PATCH_TEXT} \\(.arguments)\") else . end");
    let (recorder, _broker, server, client) = nats_matrix_setup_with(&[
        "--name",
        "callapi",
        "--tool-call-patch",
        ".",
        "--tool-call-patch",
        &failing,
    ])
    .await?;
    let args = json!({"body": {"host": SENTINEL}});
    let reply = call_tool(&client, &server, "postEcho", args).await?;
    let Err(ToolErrorPayload::Recoverable(message)) = reply.result else {
        anyhow::bail!("expected a recoverable patch failure");
    };
    let reason = "no API request was sent: --tool-call-patch patch 2 of 2 failed during evaluation";
    assert_eq!(
        serde_json::from_str::<Value>(&message)?,
        json!({"error": {"kind": "patch_error", "message": reason}})
    );
    assert_eq!(recorder.accept_count(), 0, "the API was contacted");

    // Absence means something only once the warning has arrived.
    let warning = format!("API server 'callapi': {reason}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !server.stderr().contains(&warning) {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "no patch warning on stderr: {}",
            server.stderr()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let stderr = server.stderr();
    let line = stderr.lines().find(|line| line.contains(&warning)).unwrap();
    assert!(line.contains("WARN"), "{line}");
    assert!(!line.contains("postEcho"), "{line}");
    assert!(!stderr.contains(SENTINEL), "{stderr}");
    assert!(!stderr.contains(PATCH_TEXT), "{stderr}");

    call_tool(&client, &server, "getText", json!({}))
        .await?
        .result
        .map_err(|error| anyhow::anyhow!("unscoped operation failed: {error:?}"))?;
    assert_eq!(recorder.request_count(), 1);
    Ok(())
}

/// A text body dominated by characters JSON escapes, sized for the
/// escaped-reply budget cases.
fn escaped_text_body(plain: usize, quotes: usize) -> String {
    format!("{}{}", "x".repeat(plain), "\"".repeat(quotes))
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

/// Assert the reply is a successful, bounded, text-only preview of an
/// over-limit result, and return its text.
fn assert_preview(reply: ToolReply, context: &str) -> String {
    let size = serde_json::to_vec(&reply).expect("serialize reply").len();
    let result = reply
        .result
        .unwrap_or_else(|_| panic!("{context}: a preview is not an error"));
    assert!(
        size <= 122_880 + 4096,
        "{context}: reply is bounded, {size} bytes"
    );
    assert!(
        serde_json::to_vec(&result).unwrap().len() <= 122_880,
        "{context}: preview fits the result cap"
    );
    assert_eq!(result["isError"], false, "{context}");
    assert!(
        result.get("structuredContent").is_none(),
        "{context}: the preview is text only"
    );
    let text = result["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("{context}: preview text"))
        .to_owned();
    assert!(
        text.starts_with("[Result exceeded the 122880-byte result limit"),
        "{context}: {}",
        &text[..text.len().min(200)]
    );
    text
}

/// Assert the reply is a recoverable `limit_exceeded` error with no raw
/// payload and a small serialized size.
fn assert_over_limit(reply: ToolReply, context: &str, forbidden: &[String]) {
    let serialized = serde_json::to_vec(&reply).expect("serialize reply");
    assert!(
        serialized.len() < 4096,
        "{context}: error reply must stay small, {} bytes",
        serialized.len()
    );
    let ToolErrorPayload::Recoverable(message) = reply.result.expect_err(context) else {
        panic!("{context}: expected a recoverable error");
    };
    let error: Value = serde_json::from_str(&message)
        .unwrap_or_else(|_| panic!("{context}: error doc must be JSON: {message}"));
    assert_eq!(error["error"]["kind"], "limit_exceeded", "{message}");
    for needle in forbidden {
        assert!(
            !message.contains(needle.as_str()),
            "{context}: error must not echo raw payload content"
        );
    }
}

/// A spawned server without `--bearer-token` authenticates with the
/// `HARNX_OPENAPI_BEARER_TOKEN` environment value, and an explicit flag wins
/// when both are present.
#[tokio::test(flavor = "multi_thread")]
async fn nats_env_bearer_token_fallback_and_flag_precedence() -> Result<()> {
    require_nextest();
    let recorder = MockRecorder::spawn_http(Arc::new(|request| {
        let _ = request;
        PlannedResponse::json("200", vec![], br#"{"ok":true}"#.to_vec())
    }))
    .await;
    let broker = spawn_nats_server().await?;
    let spec = common::fixture_path("hosting.json")
        .to_string_lossy()
        .into_owned();
    let base_args = || {
        vec![
            "--spec".to_string(),
            spec.clone(),
            "--base-url".to_string(),
            recorder.url(""),
            "--allow-destination".to_string(),
            "127.0.0.1".to_string(),
        ]
    };
    let client = connect(broker.url()).await;

    // Environment fallback: no flag, token only in the environment.
    let env = vec![(
        "HARNX_OPENAPI_BEARER_TOKEN".to_string(),
        "env-fallback-bearer".to_string(),
    )];
    let server = ServerProcess::spawn_nats_with_env(broker.url(), &base_args(), &env);
    wait_for_registration(&client, &server).await?;
    let reply = call_tool(
        &client,
        &server,
        "postEcho",
        json!({"body": {"value": "env"}}),
    )
    .await?;
    assert_eq!(
        reply.result.expect("env-bearer call must succeed")["status"],
        200
    );
    assert_eq!(
        recorder.requests()[0].header("Authorization"),
        Some("Bearer env-fallback-bearer")
    );

    // Flag precedence over the same environment variable.
    let mut args = base_args();
    args.push("--bearer-token".to_string());
    args.push("flag-bearer".to_string());
    let server = ServerProcess::spawn_nats_with_env(broker.url(), &args, &env);
    wait_for_registration(&client, &server).await?;
    let reply = call_tool(
        &client,
        &server,
        "postEcho",
        json!({"body": {"value": "flag"}}),
    )
    .await?;
    assert_eq!(
        reply.result.expect("flag-bearer call must succeed")["status"],
        200
    );
    assert_eq!(
        recorder.requests()[1].header("Authorization"),
        Some("Bearer flag-bearer"),
        "the --bearer-token flag must win over the environment value"
    );
    Ok(())
}

/// `--host-payload-limit` tightens the inline budgets of a serving process:
/// a small call still succeeds and a call over the tightened budget is
/// rejected before any HTTP traffic.
#[tokio::test(flavor = "multi_thread")]
async fn nats_host_payload_limit_tightens_actual_calls() -> Result<()> {
    use base64::Engine as _;

    require_nextest();
    let recorder = MockRecorder::spawn_http(Arc::new(|_| {
        PlannedResponse::json("200", vec![], br#"{"ok":true}"#.to_vec())
    }))
    .await;
    let broker = spawn_nats_server().await?;
    let spec = common::fixture_path("hosting.json")
        .to_string_lossy()
        .into_owned();
    let args = vec![
        "--spec".to_string(),
        spec,
        "--base-url".to_string(),
        recorder.url(""),
        "--bearer-token".to_string(),
        BEARER.to_string(),
        "--allow-destination".to_string(),
        "127.0.0.1".to_string(),
        "--host-payload-limit".to_string(),
        "65536".to_string(),
    ];
    let server = ServerProcess::spawn_nats(broker.url(), &args);
    let client = connect(broker.url()).await;
    wait_for_registration(&client, &server).await?;

    // A small call is unaffected by the tightened budgets.
    let reply = call_tool(
        &client,
        &server,
        "postEcho",
        json!({"body": {"value": [1, 2, 3]}}),
    )
    .await?;
    assert_eq!(
        reply.result.expect("small call must succeed")["status"],
        200
    );

    // 100,000 base64 bytes are far past the tightened cap; the rejection
    // happens before any HTTP traffic, without weakening the stock limits.
    let sent_before = recorder.request_count();
    let b64 = base64::engine::general_purpose::STANDARD.encode(vec![0xEEu8; 100_000]);
    let reply = call_tool(
        &client,
        &server,
        "postBytes",
        json!({"body": {"content_type": "application/octet-stream", "encoding": "base64", "base64": b64}}),
    )
    .await?;
    assert_over_limit(reply, "tightened-limit request", &[]);
    assert_eq!(
        recorder.request_count(),
        sent_before,
        "a tightened-budget rejection must never reach the API"
    );
    Ok(())
}

/// A catalog whose registration exceeds the broker's cap must fail startup
/// with the measured size in an actionable error and leave no partial
/// registration behind.
#[tokio::test(flavor = "multi_thread")]
async fn oversized_catalog_registration_fails_with_measured_size_and_no_partial_registration(
) -> Result<()> {
    require_nextest();
    // Far below the pinned catalog's ~672 KB compact registration.
    const CAP: usize = 131_072;
    let broker = crate::hosting::spawn_nats_server_with_max_payload(CAP).await?;
    let args = jira_server_args("http://127.0.0.1:9", &[]);
    let mut server = ServerProcess::spawn_nats(broker.url(), &args);

    let status = tokio::time::timeout(Duration::from_secs(30), server.child.wait())
        .await
        .context("server must exit when its registration exceeds the broker cap")??;
    assert!(
        !status.success(),
        "registration above the broker cap must fail startup, exit {status}"
    );
    let stderr = server.stderr();
    assert!(
        stderr.contains("publish tool registration"),
        "diagnostic must name the registration publish: {stderr}"
    );
    // The measured serialized size is present and above the cap that
    // rejected it, so the operator can act on both numbers.
    let measured = stderr
        .split(" of ")
        .find_map(|part| part.split(" bytes").next()?.parse::<usize>().ok())
        .unwrap_or_else(|| panic!("diagnostic must report the measured size: {stderr}"));
    assert!(
        measured > CAP,
        "measured registration {measured} bytes must exceed the {CAP}-byte cap: {stderr}"
    );

    // No partial registration: the KV key the server would own stays absent.
    let client = connect(broker.url()).await;
    let revision = crate::hosting::registration_revision(&client, &server).await?;
    assert!(
        revision.is_none(),
        "a failed registration must not leave a KV entry behind"
    );
    drop(server);
    Ok(())
}
