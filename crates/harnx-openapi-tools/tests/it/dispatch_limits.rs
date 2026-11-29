//! Dispatcher structural argument limits: independent JSON nesting depth
//! and value-count ceilings that reject oversized arguments before any HTTP
//! traffic, without falling back on the serialized byte budgets.

use std::sync::Arc;

use crate::dispatch_recorder::{MockRecorder, PlannedResponse, RecordedRequest};
use harnx_openapi_tools::dispatch::{DispatchConfig, Dispatcher};
use harnx_openapi_tools::{Catalog, SpecDocument};
use harnx_toolset::{ToolInvokeError, Toolset};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

/// A catalog whose only body schema is a permissive `{"type": "object"}`: no
/// string lengths, property sets, or numeric ranges could reject the deep or
/// wide argument trees below, so any rejection must come from the structural
/// limits themselves.
fn limits_catalog() -> Catalog {
    let doc = SpecDocument::from_value(json!({
        "openapi": "3.0.3",
        "info": {"title": "Dispatch Limits Test API", "version": "1.0.0"},
        "paths": {
            "/items": {
                "post": {
                    "operationId": "createItem",
                    "requestBody": {
                        "required": true,
                        "content": {"application/json": {"schema": {"type": "object"}}}
                    },
                    "responses": {"201": {"description": "created"}}
                }
            }
        }
    }))
    .unwrap();
    Catalog::build(&doc, "limitsapi").unwrap()
}

fn ok_json_echo(_req: &RecordedRequest) -> PlannedResponse {
    PlannedResponse::json("201 Created", vec![], r#"{"ok":true}"#)
}

fn static_bearer_config(api: &MockRecorder) -> DispatchConfig {
    let mut config = DispatchConfig {
        base_url: Some(api.url("/api")),
        bearer_token: Some("tok-limits-3f9a+/=".to_string()),
        ..DispatchConfig::default()
    };
    config.allow_destination("127.0.0.1", Some(api.port));
    config
}

/// Recoverable limit rejection, decoded from the tool error payload.
async fn invoke_limit_error(dispatcher: &Dispatcher, args: Value) -> (String, String) {
    let err = dispatcher
        .invoke("createItem", args, CancellationToken::new())
        .await
        .expect_err("structural limit should reject the arguments");
    let ToolInvokeError::Recoverable(raw) = err else {
        panic!("expected ToolInvokeError::Recoverable, got {err:?}");
    };
    let payload: Value =
        serde_json::from_str(&raw).unwrap_or_else(|e| panic!("non-JSON error payload {raw}: {e}"));
    let error = &payload["error"];
    (
        error["kind"]
            .as_str()
            .unwrap_or_else(|| panic!("missing error kind in {payload}"))
            .to_string(),
        error["message"]
            .as_str()
            .unwrap_or_else(|| panic!("missing error message in {payload}"))
            .to_string(),
    )
}

/// `{"body": {"a": {"a": … }}} nested `depth` levels inside the body.
fn nested_body(depth: usize) -> Value {
    let mut value = json!({"leaf": true});
    for _ in 0..depth {
        value = json!({"a": value});
    }
    json!({"body": value})
}

/// `{"body": {"items": [0, 0, … count zeros)}}`: a wide but schema-valid
/// object body.
fn wide_body(count: usize) -> Value {
    let items = vec![0usize; count];
    json!({"body": {"items": items}})
}

#[tokio::test]
async fn depth_ceiling_rejects_deep_arguments_before_http() {
    harnx_core::require_nextest();
    let api = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let dispatcher = Dispatcher::new(limits_catalog(), static_bearer_config(&api)).unwrap();

    // 80 levels of nesting serialize to well under a kilobyte, so the inline
    // request byte budget cannot be what rejects; the depth ceiling must.
    let args = nested_body(80);
    assert!(
        serde_json::to_string(&args).unwrap().len() < 1024,
        "fixture must stay far below the request byte budget"
    );
    let (kind, message) = invoke_limit_error(&dispatcher, args).await;
    assert_eq!(kind, "limit_exceeded");
    assert!(message.contains("nesting"), "{message}");
    assert_eq!(
        api.request_count(),
        0,
        "depth limit must reject before HTTP"
    );

    // Within the ceiling the same shape is accepted and reaches the API.
    let dispatcher = Dispatcher::new(limits_catalog(), static_bearer_config(&api)).unwrap();
    dispatcher
        .invoke("createItem", nested_body(40), CancellationToken::new())
        .await
        .expect("40 levels of nesting must be accepted");
    assert_eq!(api.request_count(), 1, "control call must reach the API");
}

#[tokio::test]
async fn value_ceiling_rejects_wide_arguments_before_http() {
    harnx_core::require_nextest();
    let api = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let dispatcher = Dispatcher::new(limits_catalog(), static_bearer_config(&api)).unwrap();

    // 32,769 small integers serialize to ~65 KB, far below the ~504 KB inline
    // request budget: the value-count ceiling must be what rejects.
    let args = wide_body(32_769);
    assert!(
        serde_json::to_string(&args).unwrap().len() < 100 * 1024,
        "fixture must stay far below the request byte budget"
    );
    let (kind, message) = invoke_limit_error(&dispatcher, args).await;
    assert_eq!(kind, "limit_exceeded");
    assert!(message.contains("too many values"), "{message}");
    assert_eq!(
        api.request_count(),
        0,
        "value limit must reject before HTTP"
    );

    // Within the ceiling the same shape is accepted and reaches the API.
    let dispatcher = Dispatcher::new(limits_catalog(), static_bearer_config(&api)).unwrap();
    dispatcher
        .invoke("createItem", wide_body(4_096), CancellationToken::new())
        .await
        .expect("4,096 values must be accepted");
    assert_eq!(api.request_count(), 1, "control call must reach the API");
}
