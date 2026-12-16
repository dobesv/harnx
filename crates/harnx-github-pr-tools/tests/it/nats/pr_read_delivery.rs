// SPDX-License-Identifier: MIT OR Apache-2.0

//! Read results travel the real NATS tool path intact: a default-budget result and one
//! near the 512 KiB ceiling both arrive as replies within the broker's payload limit.

use super::{
    pr_read::{encoded_len, rich_pr},
    Env, AGENT, PR_URL,
};
use crate::{fetch::world_with, mock::Mock};
use harnx_core::instance::ServerScope;
use harnx_nats_common::connect::NatsConnection;
use harnx_toolset::{ToolReply, ToolRequest, HDR_CALL_ID, HDR_IDEMPOTENCY_KEY};
use harnx_toolset_server::{serve_with_shutdown, ServeLifecycle};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

/// One tool call over NATS, as an agent's runtime sends it; panics on a tool error.
pub(super) async fn request(
    env: &Env,
    scope: &ServerScope,
    tool: &str,
    call_id: &str,
    args: Value,
) -> Value {
    let request = ToolRequest {
        user_id: None,
        input_responses: None,
        request_state: None,
        run_context: None,
        replay: None,
        operation_id: call_id.into(),
        call_id: call_id.into(),
        tool: tool.into(),
        args,
        parent_session_id: Some("delivery_test".into()),
        parent_agent: Some(AGENT.into()),
        parent_local_session_id: Some("s1".into()),
        tool_call_id: Some(call_id.into()),
        capabilities: Default::default(),
        tool_round: None,
    };
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(HDR_CALL_ID, call_id);
    headers.insert(HDR_IDEMPOTENCY_KEY, call_id);
    let subject = scope.tool_subject("____github_pr", tool);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let message = loop {
        match env
            .client
            .request_with_headers(
                subject.clone(),
                headers.clone(),
                serde_json::to_vec(&request).unwrap().into(),
            )
            .await
        {
            Ok(message) => break message,
            Err(error) if error.kind() == async_nats::RequestErrorKind::NoResponders => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "server did not register"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => panic!("tool request failed: {error}"),
        }
    };
    let reply: ToolReply = serde_json::from_slice(&message.payload).unwrap();
    reply
        .result
        .unwrap_or_else(|error| panic!("tool error: {error:?}"))
}

#[tokio::test]
async fn default_and_near_maximum_results_arrive_over_nats() {
    let mut pr = rich_pr("");
    // Escaped and multibyte text, well over the largest budget.
    pr.diff = Some(format!(
        "diff --git a/a b/a\n{}",
        "+é \"quoted\"\t漢\n".repeat(80_000)
    ));
    let env = Env::with_mock(Mock::start(world_with(pr)).await).await;
    let scope = ServerScope::new();
    let shutdown = CancellationToken::new();
    let tools = Arc::new(env.tools_with(env.tools_access(), None));
    let server = tokio::spawn(serve_with_shutdown(
        tools,
        scope.clone(),
        NatsConnection {
            client: env.client.clone(),
            replicas: 1,
        },
        ServeLifecycle::new(shutdown.clone(), None),
    ));

    for (call_id, budget) in [("default", None), ("largest", Some(524_288))] {
        let mut args = json!({"pr_url": PR_URL});
        if let Some(budget) = budget {
            args["max_output_bytes"] = json!(budget);
        }
        let mut result = request(&env, &scope, "get_pull_request_diff", call_id, args).await;
        // Dispatch adds execution metadata after the tool returns; the budget covers the
        // tool's own result.
        if let Some(object) = result.as_object_mut() {
            object.remove("_meta");
        }
        let limit = budget.unwrap_or(131_072);
        let size = encoded_len(&result);
        assert!(size <= limit, "{call_id}: {size} > {limit}");
        assert!(
            size > limit - 1024,
            "{call_id}: {size} leaves the budget unused"
        );
        assert_eq!(result["truncated"], true);
        assert_eq!(result["source"], "diff_api");
    }
    shutdown.cancel();
    server.await.unwrap().unwrap();
}
