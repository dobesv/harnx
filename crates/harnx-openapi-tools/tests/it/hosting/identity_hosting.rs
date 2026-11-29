//! Real-hosting acceptance for the opt-in identity headers: a spawned NATS
//! server receives worker-shaped requests whose `ToolRequest` carries user
//! and session identity, and the upstream API sees the local session id and
//! user id — never the caller's storage key. The same configuration hosted
//! over MCP sends no identity, because MCP invocations carry no context.

use std::sync::Arc;

use anyhow::Result;
use harnx_core::require_nextest;
use serde_json::json;

use crate::common;
use crate::dispatch_recorder::{MockRecorder, PlannedResponse};
use crate::hosting::{
    call_tool_request, spawn_nats_server, tool_request, wait_for_registration, McpStdioSession,
    ServerProcess,
};

const BEARER: &str = "identity-hosting-bearer";
const SESSION_HEADER: &str = "X-Harnx-Session";
const USER_HEADER: &str = "X-Harnx-User";
/// A plausible-looking storage key that must never travel as the session id.
const PARENT_STORAGE_KEY: &str = "pantheon/other/a1b2c3d4e5f6a7b8c9d0e1f2";

fn identity_args(base_url: &str) -> Vec<String> {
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
        "--session-id-header".to_string(),
        SESSION_HEADER.to_string(),
        "--user-id-header".to_string(),
        USER_HEADER.to_string(),
    ]
}

async fn connect(url: &str) -> async_nats::Client {
    async_nats::ConnectOptions::new()
        .connect(url)
        .await
        .expect("connect test client")
}

/// NATS hosting: a worker-shaped request with `user_id`, a local session id
/// and a different parent storage key sends the user id and the local session
/// id upstream, never the storage key.
#[tokio::test(flavor = "multi_thread")]
async fn nats_identity_headers_carry_user_id_and_local_session_id() -> Result<()> {
    require_nextest();
    let recorder = MockRecorder::spawn_http(Arc::new(|_| {
        PlannedResponse::json("200", vec![], br#"{"ok":true}"#.to_vec())
    }))
    .await;
    let broker = spawn_nats_server().await?;
    let server = ServerProcess::spawn_nats(broker.url(), &identity_args(&recorder.url("")));
    let client = connect(broker.url()).await;
    wait_for_registration(&client, &server).await?;

    let mut request = tool_request("postEcho", json!({"body": {"value": [1, 2, 3]}}));
    request.user_id = Some("alice@example.com".to_string());
    request.parent_local_session_id = Some("ab12cd".to_string());
    request.parent_agent = Some("pantheon/other".to_string());
    request.parent_session_id = Some(PARENT_STORAGE_KEY.to_string());
    let reply = call_tool_request(&client, &server, request).await?;

    let envelope = reply.result.expect("identity-hosted call must succeed");
    assert_eq!(envelope["status"], json!(200));
    let requests = recorder.requests();
    assert_eq!(requests.len(), 1, "one upstream request: {requests:?}");
    assert_eq!(requests[0].header(USER_HEADER), Some("alice@example.com"));
    assert_eq!(
        requests[0].header(SESSION_HEADER),
        Some("ab12cd"),
        "the session header must carry the 6-char local session id"
    );
    for (name, value) in &requests[0].headers {
        assert!(
            !value.contains(PARENT_STORAGE_KEY),
            "the storage key must never reach the upstream API (header {name})"
        );
    }
    assert_eq!(
        requests[0].header("Authorization"),
        Some("Bearer identity-hosting-bearer"),
        "identity rides beside the operator credential"
    );
    Ok(())
}

/// MCP hosting: the same operator configuration sends no identity headers,
/// because MCP invocations carry no trusted session or user context.
#[tokio::test(flavor = "multi_thread")]
async fn mcp_hosted_calls_carry_no_identity_headers() -> Result<()> {
    require_nextest();
    let recorder = MockRecorder::spawn_http(Arc::new(|_| {
        PlannedResponse::json("200", vec![], br#"{"ok":true}"#.to_vec())
    }))
    .await;
    let mut session = McpStdioSession::spawn(&identity_args(&recorder.url("")));
    session.initialize().await?;

    let reply = session
        .tools_call("postEcho", json!({"body": {"value": 7}}))
        .await?;
    assert_eq!(reply["result"]["isError"], false, "{reply}");

    let requests = recorder.requests();
    assert_eq!(requests.len(), 1, "one upstream request: {requests:?}");
    assert!(
        requests[0].header(SESSION_HEADER).is_none(),
        "MCP-hosted calls carry no session identity"
    );
    assert!(
        requests[0].header(USER_HEADER).is_none(),
        "MCP-hosted calls carry no user identity"
    );
    session.shutdown().await
}
