//! Message patches in the bridge's NATS serving process: the published
//! registration, an MRTR resume and the recoverable error payload.

use super::{calls, pendo_script, PENDO_LIST_PATCH};
use crate::bridge_roundtrip::{
    spawn_nats_server, tool_request, wait_for_registration, NatsServerHandle, TOKEN,
};
use crate::direct_call::Fixture;
use anyhow::{Context, Result};
use harnx_core::instance::ServerScope;
use harnx_toolset::{
    server_identity_token, Registration, ToolErrorPayload, ToolReply, ToolRequest, HDR_CALL_ID,
    HDR_IDEMPOTENCY_KEY,
};
use serde_json::json;
use std::process::Stdio;

const SERVER: &str = "pendo";

/// A serving bridge wrapping `harnx-mock-mcp`, registered on a private broker.
struct Serving {
    _broker: NatsServerHandle,
    tools: ToolClient,
    bridge: tokio::process::Child,
    registration: Registration,
}

/// Calls the serving bridge's tools over NATS.
struct ToolClient {
    client: async_nats::Client,
    scope: ServerScope,
}

impl Serving {
    async fn start(fixture: &Fixture, flags: &[&str]) -> Result<Option<Self>> {
        let Some(broker) = spawn_nats_server().await? else {
            return Ok(None);
        };
        let scope = ServerScope::new();
        let mut args = vec!["--name", SERVER];
        args.extend_from_slice(flags);
        let bridge = fixture
            .command(&args, false)
            .env("HARNX_SERVER_SCOPE", scope.as_str())
            .env("HARNX_NATS_URL", &broker.url)
            .env("HARNX_NATS_TOKEN", TOKEN)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .context("spawn serving bridge")?;
        let client = async_nats::ConnectOptions::with_token(TOKEN.into())
            .connect(&broker.url)
            .await?;
        let identity = server_identity_token(None, "", SERVER);
        let registration = wait_for_registration(&client, &scope, &identity).await?;
        Ok(Some(Self {
            _broker: broker,
            tools: ToolClient { client, scope },
            bridge,
            registration,
        }))
    }

    async fn stop(mut self) -> Result<()> {
        let pid = self.bridge.id().context("running bridge pid")?;
        // SAFETY: pid belongs to the bridge this test spawned.
        assert_eq!(unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) }, 0);
        tokio::time::timeout(std::time::Duration::from_secs(30), self.bridge.wait())
            .await
            .context("bridge did not exit within 30s of SIGTERM")??;
        Ok(())
    }
}

impl ToolClient {
    async fn call(&self, request: &ToolRequest) -> Result<ToolReply> {
        let mut headers = async_nats::HeaderMap::new();
        headers.insert(HDR_CALL_ID, request.call_id.as_str());
        headers.insert(HDR_IDEMPOTENCY_KEY, request.call_id.as_str());
        let identity = server_identity_token(None, "", SERVER);
        let message = self
            .client
            .request_with_headers(
                self.scope.tool_subject(&identity, &request.tool),
                headers,
                serde_json::to_vec(request)?.into(),
            )
            .await?;
        Ok(serde_json::from_slice(&message.payload)?)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn serving_registration_hides_sub_id_and_calls_carry_it() -> Result<()> {
    let fixture = Fixture::new(pendo_script(json!({})))?;
    let Some(serving) = Serving::start(
        &fixture,
        &[
            "--tools-list-patch",
            PENDO_LIST_PATCH,
            "--tool-call-patch",
            r#".arguments.subId = "sub-from-config""#,
        ],
    )
    .await?
    else {
        return Ok(());
    };
    let lookup = &serving.registration.tools[0];
    assert_eq!(lookup.name, "lookup");
    assert!(lookup.input_schema["properties"].get("subId").is_none());
    assert_eq!(lookup.input_schema["required"], json!(["query"]));

    let mut request = tool_request("pendo-call", "lookup");
    request.args = json!({"query": "accounts"});
    let reply = serving.tools.call(&request).await?;
    assert!(reply.result.is_ok(), "{reply:?}");
    let calls = calls(&fixture)?;
    assert_eq!(
        calls[0]["params"]["arguments"],
        json!({"query": "accounts", "subId": "sub-from-config"})
    );
    serving.stop().await
}

/// The call patch runs after harnx assigns the MRTR resume fields: it can
/// read the `requestState` the bridge set and the upstream sees the copy.
#[tokio::test(flavor = "multi_thread")]
async fn call_patch_sees_the_resumed_request_state() -> Result<()> {
    let fixture = Fixture::new(pendo_script(json!({"legacy": false})))?;
    let Some(serving) = Serving::start(
        &fixture,
        &[
            "--tool-call-patch",
            ".arguments.seen_state = (.requestState | fromjson | .round)",
        ],
    )
    .await?
    else {
        return Ok(());
    };
    let mut request = tool_request("pendo-resume", "lookup");
    request.args = json!({"query": "accounts"});
    request.request_state = Some(json!({"round": 2}));
    let reply = serving.tools.call(&request).await?;
    assert!(reply.result.is_ok(), "{reply:?}");
    let calls = calls(&fixture)?;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["params"]["requestState"], r#"{"round":2}"#);
    assert_eq!(
        calls[0]["params"]["arguments"],
        json!({"query": "accounts", "seen_state": 2})
    );
    serving.stop().await
}

#[tokio::test(flavor = "multi_thread")]
async fn failing_patches_reply_recoverable_without_message_contents() -> Result<()> {
    let fixture = Fixture::new(pendo_script(json!({
        "call_result": {"content": [{"type": "text", "text": "result-sentinel"}]}
    })))?;
    let Some(serving) = Serving::start(
        &fixture,
        &[
            "--tool-call-patch",
            r#"if .arguments.block then error(.arguments.query) else . end"#,
            "--tool-result-patch",
            ".isError = \"not a bool\"",
        ],
    )
    .await?
    else {
        return Ok(());
    };
    let mut blocked = tool_request("pendo-blocked", "lookup");
    blocked.args = json!({"query": "argument-sentinel", "block": true});
    let message = recoverable(serving.tools.call(&blocked).await?)?;
    assert_eq!(
        message,
        "MCP tools/call was not sent: --tool-call-patch patch 1 of 1 failed during evaluation"
    );
    assert!(calls(&fixture)?.is_empty(), "the upstream was called");

    let mut sent = tool_request("pendo-sent", "lookup");
    sent.args = json!({"query": "fine"});
    let message = recoverable(serving.tools.call(&sent).await?)?;
    assert_eq!(
        message,
        "MCP tools/call result was discarded: --tool-result-patch output is not a valid MCP tools/call result"
    );
    assert_eq!(calls(&fixture)?.len(), 1);
    serving.stop().await
}

fn recoverable(reply: ToolReply) -> Result<String> {
    match reply.result {
        Err(ToolErrorPayload::Recoverable(message)) => {
            assert!(!message.contains("sentinel"), "{message}");
            Ok(message)
        }
        other => anyhow::bail!("expected a recoverable error, got {other:?}"),
    }
}
