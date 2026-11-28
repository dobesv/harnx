//! Dispatcher route-prefix regressions (final review cycle 2, R7): a hostile
//! configured path template must not escape the operator's base-URL prefix,
//! including via TAB/CR/LF that `Url::set_path` strips before dot-segment
//! resolution, and the postcheck must enforce a segment boundary so a sibling
//! path (`/tenant-a-admin` for prefix `/tenant-a`) is refused. Legitimate base
//! prefixes and dynamic path values keep working unchanged.

use std::sync::Arc;

use harnx_openapi_tools::dispatch::{DispatchConfig, Dispatcher};
use harnx_openapi_tools::{Catalog, SpecDocument};
use harnx_toolset::{ToolInvokeError, Toolset};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::dispatch_recorder::{MockRecorder, PlannedResponse};

fn prefix_catalog(paths: Value) -> Catalog {
    let document = SpecDocument::from_value(json!({
        "openapi": "3.0.3",
        "info": {"title": "Route Prefix Test API", "version": "1.0.0"},
        "paths": paths
    }))
    .unwrap();
    Catalog::build(&document, "prefixapi").unwrap()
}

fn config(mock: &MockRecorder, prefix: &str) -> DispatchConfig {
    let mut config = DispatchConfig {
        base_url: Some(mock.url(prefix)),
        ..Default::default()
    };
    config.allow_destination("127.0.0.1", Some(mock.port));
    config
}

async fn recorder() -> MockRecorder {
    MockRecorder::spawn_http(Arc::new(|_| {
        PlannedResponse::empty("204 No Content", vec![])
    }))
    .await
}

fn recoverable(error: ToolInvokeError) -> Value {
    let ToolInvokeError::Recoverable(text) = error else {
        panic!("expected ToolInvokeError::Recoverable, got {error:?}")
    };
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("non-JSON error payload {text}: {error}"))
}

async fn invoke(
    dispatcher: &Dispatcher,
    tool: &str,
    args: Value,
) -> Result<Value, ToolInvokeError> {
    dispatcher
        .invoke(tool, args, CancellationToken::new())
        .await
}

#[tokio::test]
async fn prefix_escape_templates_reject_before_any_http() {
    harnx_core::require_nextest();
    let mock = recorder().await;
    // Every template below used to (or would) escape prefix `/tenant-a`:
    // `..\t`-style literals survive the exact `.`/`..` segment check, then
    // `Url::set_path` strips the control character and resolves the now-literal
    // `..`, popping the prefix segment; the sibling segment lands in the
    // request target. Percent-encoded forms must not bypass via decoding.
    let catalog = prefix_catalog(json!({
        "/..\t/tenant-a-admin": {"get": {"operationId": "escapeTab", "responses": {}}},
        "/..\r/tenant-a-admin": {"get": {"operationId": "escapeCr", "responses": {}}},
        "/..\n/tenant-a-admin": {"get": {"operationId": "escapeLf", "responses": {}}},
        "/../tenant-a-admin": {"get": {"operationId": "escapeDots", "responses": {}}},
        "/%2e%2e/tenant-a-admin": {"get": {"operationId": "escapeEncoded", "responses": {}}},
        "/items/%2e%2e%2f%2e%2e/tenant-a-admin": {"get": {"operationId": "escapeLayered", "responses": {}}},
        "/%252e%252e/tenant-a-admin": {"get": {"operationId": "escapeDoubleEncoded", "responses": {}}},
        "/{id}": {"get": {
            "operationId": "escapePlaceholder",
            "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}],
            "responses": {}
        }}
    }));
    let dispatcher = Dispatcher::new(catalog, config(&mock, "/tenant-a")).unwrap();
    for tool in [
        "escapeTab",
        "escapeCr",
        "escapeLf",
        "escapeDots",
        "escapeEncoded",
        "escapeLayered",
        "escapeDoubleEncoded",
    ] {
        let payload = recoverable(invoke(&dispatcher, tool, json!({})).await.unwrap_err());
        assert_eq!(
            payload["error"]["kind"], "invalid_input",
            "{tool}: {payload}"
        );
    }
    let payload = recoverable(
        invoke(
            &dispatcher,
            "escapePlaceholder",
            json!({"path": {"id": ".."}}),
        )
        .await
        .unwrap_err(),
    );
    assert_eq!(payload["error"]["kind"], "invalid_input", "{payload}");
    // Nothing above may reach the network, not even a connection.
    assert_eq!(mock.accept_count(), 0, "rejected routes must send no HTTP");
    assert_eq!(mock.request_count(), 0);
}

#[tokio::test]
async fn legitimate_prefix_and_dynamic_values_keep_their_wire_targets() {
    harnx_core::require_nextest();
    let mock = recorder().await;
    let catalog = prefix_catalog(json!({
        "/items/{id}": {"get": {
            "operationId": "getItem",
            "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}],
            "responses": {}
        }},
        "/admin": {"get": {"operationId": "adminPanel", "responses": {}}}
    }));
    // Trailing-slash base URL: the prefix still lands on a segment boundary.
    let dispatcher = Dispatcher::new(catalog, config(&mock, "/tenant-a/")).unwrap();
    let result = invoke(&dispatcher, "getItem", json!({"path": {"id": "x/1?"}}))
        .await
        .unwrap();
    assert_eq!(
        result,
        json!({"status": 204, "headers": {}, "body_encoding": "empty", "body": null})
    );
    let result = invoke(&dispatcher, "adminPanel", json!({})).await.unwrap();
    assert_eq!(
        result,
        json!({"status": 204, "headers": {}, "body_encoding": "empty", "body": null})
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    // Dynamic values stay percent-encoded: separators and control characters
    // in a path parameter can never influence URL parsing.
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].target, "/tenant-a/items/x%2F1%3F");
    assert_eq!(requests[1].target, "/tenant-a/admin");

    // A control character inside a dynamic value is encoded, not stripped:
    // the request stays inside the prefix with an exact wire target.
    let result = invoke(&dispatcher, "getItem", json!({"path": {"id": "\t"}}))
        .await
        .unwrap();
    assert_eq!(result["status"], json!(204));
    assert_eq!(mock.requests()[2].target, "/tenant-a/items/%09");
}
