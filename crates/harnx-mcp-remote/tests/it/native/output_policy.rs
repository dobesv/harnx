#![cfg(test)]
//! Output policy flags in native mode: the policy bounds the patched upstream
//! result, the first matching `--tool-result-policy` wins, and the retained
//! original is readable by `cid:` through the real `attachment_read`.

use harnx_attachment_tools::{handlers::attachment_read, ResultStyle};
use harnx_toolset::{SessionRef, ToolInvocation, ToolInvocationContext, Toolset as _};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::fixture::*;
use crate::native_common::*;

/// Replaces every result with a 300-item JSON document, so the upstream
/// answer is well over the 4 KiB policy cap but under the 128 KiB default.
const BIG_JSON_PATCH: &str = r#".content = [{type: "text", text: ({items: [range(300) | {id: ., name: "item \(.)"}]} | tojson)}]"#;

fn big_json() -> String {
    let items: Vec<Value> = (0..300)
        .map(|id| json!({ "id": id, "name": format!("item {id}") }))
        .collect();
    json!({ "items": items }).to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_tool_policy_outlines_oversized_json_with_a_readable_cid() {
    harnx_core::require_nextest();
    let (_keys, fixture, _upstream) = custom_fixture(&[
        "--tool-result-patch",
        BIG_JSON_PATCH,
        "--tool-result-policy",
        "search*=max_bytes:65536",
        "--tool-result-policy",
        "who*=shape:json,max_bytes:4096",
        // Never reached for `whoami`: the first match above wins.
        "--tool-result-policy",
        "*=retain:false",
    ])
    .await;
    connect_user(
        &fixture.server.toolset,
        &fixture.http_base,
        Some("alice"),
        ALICE_TOKEN,
    )
    .await
    .expect("connect alice");
    wait_for_catalog_tool(&fixture.server.lifecycle, &alice_principal(), "whoami").await;

    let session = SessionRef {
        agent: Some("pantheon/tester".into()),
        session_id: "sess01".into(),
    };
    let result = fixture
        .server
        .toolset
        .invoke_with_context(ToolInvocation {
            tool: "whoami".into(),
            args: json!({}),
            context: ToolInvocationContext {
                user_id: Some("alice".into()),
                invoking_session: Some(session),
                ..Default::default()
            },
            cancel: CancellationToken::new(),
        })
        .await
        .expect("whoami succeeds");

    assert!(
        serde_json::to_vec(&result).unwrap().len() <= 4096,
        "{result}"
    );
    assert_ne!(result["isError"], true, "{result}");
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    assert!(text.contains("\"items\": array[300]"), "{text}");
    let url = text
        .split_whitespace()
        .find(|word| word.starts_with("cid:media:"))
        .unwrap_or_else(|| panic!("retained original named: {text}"))
        .trim_end_matches(['.', ',', ')']);

    let js = async_nats::jetstream::new(fixture.client.clone());
    let read = |args: Value| {
        let js = js.clone();
        async move {
            let read = attachment_read(
                &js,
                serde_json::from_value(args).unwrap(),
                ResultStyle::Script,
            )
            .await
            .expect("attachment_read");
            serde_json::to_value(read).unwrap()
        }
    };
    let whole = read(json!({ "url": url })).await;
    assert_eq!(
        whole["structuredContent"]["text"].as_str(),
        Some(big_json().as_str()),
        "{whole}"
    );
    let selected = read(json!({ "url": url, "select": "/items/3" })).await;
    let selected = selected["structuredContent"]["text"]
        .as_str()
        .unwrap_or_default();
    assert_eq!(
        serde_json::from_str::<Value>(selected).unwrap(),
        json!({ "id": 3, "name": "item 3" })
    );
}
