//! Local recorder and TLS/network integration tests for [`Dispatcher`]
//! authentication, 401 replay policy, credential redaction, redirect/proxy
//! boundaries, and mTLS/CA verification.

use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

use crate::dispatch_recorder::{
    assert_listener_untouched, MockRecorder, PlannedResponse, RecordedRequest, TlsFixture,
};
use harnx_openapi_tools::dispatch::{DispatchConfig, Dispatcher};
use harnx_openapi_tools::{Catalog, SpecDocument};
use harnx_toolset::{ToolInvokeError, Toolset};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

pub(crate) const CLIENT_ID: &str = "svc-dispatch-client";
pub(crate) const CLIENT_SECRET: &str = "sec-client-9a1f +/ä";
const TOKEN_CURRENT: &str = "tok-current-8b2e+/=";
const TOKEN_RETIRED: &str = "tok-retired-7c3d+/=";
const CUSTOM_HEADER_NAME: &str = "X-Custom-Auth";
const CUSTOM_HEADER_VALUE: &str = "hdr-fixed-6d4c +/=";
const STATIC_BEARER: &str = "tok-static-5e5b+/=";

fn custom_auth_header() -> String {
    format!("{}: {}", CUSTOM_HEADER_NAME, CUSTOM_HEADER_VALUE)
}

fn test_catalog() -> Catalog {
    auth_catalog(false)
}

fn auth_catalog(with_query: bool) -> Catalog {
    let mut root = json!({
        "openapi": "3.0.3",
        "info": {"title": "Dispatch Auth Test API", "version": "1.0.0"},
        "paths": {
            "/items/{id}": {
                "parameters": [
                    {"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}
                ],
                "get": {
                    "operationId": "getItem",
                    "parameters": [
                        {"name": "q", "in": "query", "schema": {"type": "string"}},
                        {"name": "X-Trace", "in": "header", "schema": {"type": "string"}}
                    ],
                    "responses": {"200": {"description": "ok"}}
                },
                "head": {
                    "operationId": "headItem",
                    "responses": {"200": {"description": "ok"}}
                },
                "options": {
                    "operationId": "optionsItem",
                    "responses": {"200": {"description": "ok"}}
                },
                "put": {
                    "operationId": "replaceItem",
                    "requestBody": {
                        "required": true,
                        "content": {"application/json": {"schema": {"type": "object"}}}
                    },
                    "responses": {"200": {"description": "ok"}}
                },
                "delete": {
                    "operationId": "deleteItem",
                    "responses": {"200": {"description": "ok"}}
                },
                "patch": {
                    "operationId": "patchItem",
                    "requestBody": {
                        "required": true,
                        "content": {"application/json": {"schema": {"type": "object"}}}
                    },
                    "responses": {"200": {"description": "ok"}}
                }
            },
            "/items": {
                "post": {
                    "operationId": "createItem",
                    "requestBody": {
                        "required": true,
                        "content": {"application/json": {"schema": {"type": "object"}}}
                    },
                    "responses": {"201": {"description": "created"}}
                }
            },
            "/trace": {
                "trace": {
                    "operationId": "traceRequest",
                    "parameters": [
                        {"name": "X-Trace", "in": "header", "schema": {"type": "string"}}
                    ],
                    "requestBody": {
                        "content": {"application/json": {"schema": {"type": "object"}}}
                    },
                    "responses": {"200": {"description": "ok"}}
                }
            }
        }
    });
    if with_query {
        root["openapi"] = json!("3.2.1");
        root["paths"]["/items/{id}"]["query"] = json!({"operationId": "queryItem"});
    }
    let doc = SpecDocument::from_value(root).unwrap();
    Catalog::build(&doc, "authapi").unwrap()
}

pub(crate) fn write_secret_file(secret: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("client-secret");
    std::fs::write(&path, format!("{secret}\r\n")).unwrap();
    (dir, path)
}

pub(crate) fn oauth_config(
    token: &MockRecorder,
    api: &MockRecorder,
    secret_file: PathBuf,
) -> DispatchConfig {
    let mut config = DispatchConfig {
        base_url: Some(api.url("/api")),
        oauth_token_url: Some(token.url("/token")),
        oauth_client_id: Some(CLIENT_ID.to_string()),
        oauth_client_secret_file: Some(secret_file),
        ..DispatchConfig::default()
    };
    config.allow_destination("127.0.0.1", Some(token.port));
    config.allow_destination("127.0.0.1", Some(api.port));
    config
}

pub(crate) fn token_json(token: &str, expires_in: Option<u64>) -> PlannedResponse {
    let mut body = json!({
        "access_token": token,
        "token_type": "Bearer",
        "refresh_token": "ignored-refresh-token"
    });
    if let Some(secs) = expires_in {
        body["expires_in"] = json!(secs);
    }
    PlannedResponse::json("200 OK", vec![], body.to_string())
}

pub(crate) fn sequential_token_responder(
    prefix: &'static str,
    expires_in: Option<u64>,
) -> crate::dispatch_recorder::DefaultResponder {
    let counter = Arc::new(AtomicUsize::new(0));
    Arc::new(move |_req: &RecordedRequest| {
        let idx = counter.fetch_add(1, Ordering::SeqCst) + 1;
        token_json(&format!("{prefix}{idx}"), expires_in)
    })
}

pub(crate) fn ok_json_echo(_req: &RecordedRequest) -> PlannedResponse {
    PlannedResponse::json("200 OK", vec![("X-Request-Id", "req-ok")], r#"{"ok":true}"#)
}

pub(crate) async fn invoke_ok(dispatcher: &Dispatcher, tool: &str, args: Value) -> Value {
    dispatcher
        .invoke(tool, args, CancellationToken::new())
        .await
        .unwrap_or_else(|err| panic!("{tool} unexpectedly failed: {err}"))
}

pub(crate) async fn invoke_recoverable(dispatcher: &Dispatcher, tool: &str, args: Value) -> Value {
    let err = dispatcher
        .invoke(tool, args, CancellationToken::new())
        .await
        .expect_err("expected recoverable error");
    let ToolInvokeError::Recoverable(raw) = err else {
        panic!("expected ToolInvokeError::Recoverable, got {err:?}");
    };
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("non-JSON error payload {raw}: {e}"))
}

fn assert_no_sentinels(label: &str, text: &str, sentinels: &[&str]) {
    for sentinel in sentinels {
        assert!(
            !text.contains(sentinel),
            "{label} leaked raw sentinel {sentinel:?}: {text}"
        );
        let form: String = url::form_urlencoded::byte_serialize(sentinel.as_bytes()).collect();
        assert!(
            !text.contains(&form),
            "{label} leaked form-encoded sentinel {form:?}: {text}"
        );
        let percent =
            percent_encoding::utf8_percent_encode(sentinel, percent_encoding::NON_ALPHANUMERIC)
                .to_string();
        assert!(
            !text.contains(&percent),
            "{label} leaked percent-encoded sentinel {percent:?}: {text}"
        );
    }
}

fn encoded(text: &str) -> String {
    percent_encoding::utf8_percent_encode(text, percent_encoding::NON_ALPHANUMERIC).to_string()
}

fn item_args(id: &str) -> Value {
    json!({"path": {"id": id}})
}

fn body_args(id: &str) -> Value {
    json!({"path": {"id": id}, "body": {"name": "widget"}})
}

#[tokio::test]
async fn trace_rejects_credentials_and_headers_before_http_but_allows_header_free_call() {
    harnx_core::require_nextest();
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let token_srv = MockRecorder::spawn_http(sequential_token_responder("trace-", None)).await;
    let api_config = || {
        let mut config = DispatchConfig {
            base_url: Some(api_srv.url("/api")),
            ..DispatchConfig::default()
        };
        config.allow_destination("127.0.0.1", Some(api_srv.port));
        config
    };

    // A TRACE operation without any configured or model-supplied headers remains permitted.
    let dispatcher = Dispatcher::new(test_catalog(), api_config()).unwrap();
    let result = invoke_ok(&dispatcher, "traceRequest", json!({})).await;
    assert_eq!(result["status"], json!(200));
    let requests = api_srv.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "TRACE");
    assert!(requests[0].header("authorization").is_none());
    assert!(requests[0].header(CUSTOM_HEADER_NAME).is_none());
    assert!(requests[0].header("X-Trace").is_none());

    // Static credentials are rejected before reaching the API.
    let mut config = api_config();
    config.bearer_token = Some(STATIC_BEARER.to_string());
    let dispatcher = Dispatcher::new(test_catalog(), config).unwrap();
    let error = invoke_recoverable(&dispatcher, "traceRequest", json!({})).await;
    assert_eq!(error["error"]["kind"], json!("invalid_input"));
    assert_eq!(
        error["error"]["message"],
        json!("TRACE cannot send credentialed or caller-supplied headers")
    );
    assert_eq!(api_srv.request_count(), 1);

    // Operator-supplied fixed headers and caller-supplied operation headers are also rejected.
    let mut config = api_config();
    config.headers.push(custom_auth_header());
    let dispatcher = Dispatcher::new(test_catalog(), config).unwrap();
    let error = invoke_recoverable(&dispatcher, "traceRequest", json!({})).await;
    assert_eq!(error["error"]["kind"], json!("invalid_input"));
    assert_eq!(api_srv.request_count(), 1);

    let dispatcher = Dispatcher::new(test_catalog(), api_config()).unwrap();
    let error = invoke_recoverable(
        &dispatcher,
        "traceRequest",
        json!({"headers": {"X-Trace": "caller-value"}}),
    )
    .await;
    assert_eq!(error["error"]["kind"], json!("invalid_input"));
    assert_eq!(api_srv.request_count(), 1);

    // OAuth adds credentials in the HTTP layer, so assert its token endpoint is untouched too.
    let (_dir, secret_path) = write_secret_file(CLIENT_SECRET);
    let mut config = api_config();
    config.oauth_token_url = Some(token_srv.url("/token"));
    config.oauth_client_id = Some(CLIENT_ID.to_string());
    config.oauth_client_secret_file = Some(secret_path);
    config.allow_destination("127.0.0.1", Some(token_srv.port));
    let dispatcher = Dispatcher::new(test_catalog(), config).unwrap();
    let error = invoke_recoverable(&dispatcher, "traceRequest", json!({})).await;
    assert_eq!(error["error"]["kind"], json!("invalid_input"));
    assert_eq!(api_srv.request_count(), 1);
    assert_eq!(token_srv.request_count(), 0);
}

#[tokio::test]
async fn trace_rejects_admitted_body_before_http_but_allows_body_free_call() {
    harnx_core::require_nextest();
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let mut config = DispatchConfig {
        base_url: Some(api_srv.url("/api")),
        ..DispatchConfig::default()
    };
    config.allow_destination("127.0.0.1", Some(api_srv.port));
    let dispatcher = Dispatcher::new(test_catalog(), config).unwrap();

    let result = invoke_ok(&dispatcher, "traceRequest", json!({})).await;
    assert_eq!(result["status"], json!(200));
    let requests = api_srv.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "TRACE");
    assert!(requests[0].body.is_empty());
    assert!(requests[0].header("content-type").is_none());

    let error = invoke_recoverable(
        &dispatcher,
        "traceRequest",
        json!({"body": {"value": "must not be sent"}}),
    )
    .await;
    assert_eq!(error["error"]["kind"], json!("invalid_input"));
    assert_eq!(
        error["error"]["message"],
        json!("TRACE cannot send a request body")
    );
    assert_eq!(api_srv.request_count(), 1, "body-bearing TRACE reached API");
}

#[tokio::test]
async fn lazy_oauth_acquires_on_first_invoke_reuses_cache_and_sends_scopes_only_to_idp() {
    harnx_core::require_nextest();
    let token_srv = MockRecorder::spawn_http(sequential_token_responder("tok-", Some(3600))).await;
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let (_dir, secret_path) = write_secret_file(CLIENT_SECRET);

    let mut config = oauth_config(&token_srv, &api_srv, secret_path);
    config.oauth_scopes = vec!["read".to_string(), "write".to_string()];
    config.headers.push(custom_auth_header());

    let dispatcher = Dispatcher::new(test_catalog(), config).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    assert_eq!(token_srv.accept_count(), 0, "OAuth exchange must be lazy");
    assert_eq!(api_srv.accept_count(), 0);

    let first = invoke_ok(&dispatcher, "getItem", item_args("1")).await;
    assert_eq!(first["status"], json!(200));
    assert_eq!(token_srv.request_count(), 1);
    assert_eq!(api_srv.request_count(), 1);

    let second = invoke_ok(&dispatcher, "getItem", item_args("2")).await;
    assert_eq!(second["status"], json!(200));
    assert_eq!(token_srv.request_count(), 1, "cached token must be reused");
    assert_eq!(api_srv.request_count(), 2);

    let token_req = &token_srv.requests()[0];
    assert_eq!(token_req.method, "POST");
    assert_eq!(token_req.target, "/token");
    assert!(token_req.header(CUSTOM_HEADER_NAME).is_none());
    let form: Vec<_> = url::form_urlencoded::parse(&token_req.body)
        .into_owned()
        .collect();
    assert!(form.contains(&("grant_type".into(), "client_credentials".into())));
    assert!(form.contains(&("client_id".into(), CLIENT_ID.into())));
    assert!(form.contains(&("client_secret".into(), CLIENT_SECRET.into())));
    assert!(form.contains(&("scope".into(), "read write".into())));

    for api_req in api_srv.requests() {
        assert_eq!(api_req.header("authorization"), Some("Bearer tok-1"));
        assert_eq!(
            api_req.header(CUSTOM_HEADER_NAME),
            Some(CUSTOM_HEADER_VALUE)
        );
    }
}

#[tokio::test]
async fn oauth_pre_expiry_rotation_retires_first_token_and_uses_fresh_token() {
    harnx_core::require_nextest();
    let token_srv = MockRecorder::spawn_http(sequential_token_responder("rot-", Some(2))).await;
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let (_dir, secret_path) = write_secret_file(CLIENT_SECRET);
    let dispatcher = Dispatcher::new(
        test_catalog(),
        oauth_config(&token_srv, &api_srv, secret_path),
    )
    .unwrap();

    invoke_ok(&dispatcher, "getItem", item_args("1")).await;
    invoke_ok(&dispatcher, "getItem", item_args("2")).await;

    assert_eq!(
        token_srv.request_count(),
        2,
        "expires_in<=60s triggers proactive refresh"
    );
    let api_reqs = api_srv.requests();
    assert_eq!(api_reqs[0].header("authorization"), Some("Bearer rot-1"));
    assert_eq!(api_reqs[1].header("authorization"), Some("Bearer rot-2"));
}

#[tokio::test]
async fn oauth_conflicts_and_incomplete_config_fail_before_network_io() {
    harnx_core::require_nextest();
    let token_srv = MockRecorder::spawn_http(sequential_token_responder("tok-", None)).await;
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let (_dir, secret_path) = write_secret_file(CLIENT_SECRET);

    let mut with_bearer = oauth_config(&token_srv, &api_srv, secret_path.clone());
    with_bearer.bearer_token = Some(STATIC_BEARER.to_string());
    assert!(Dispatcher::new(test_catalog(), with_bearer).is_err());

    let mut with_auth_hdr = oauth_config(&token_srv, &api_srv, secret_path.clone());
    with_auth_hdr
        .headers
        .push("Authorization: Basic dXNlcjpwYXNz".to_string());
    assert!(Dispatcher::new(test_catalog(), with_auth_hdr).is_err());

    let mut missing_id = oauth_config(&token_srv, &api_srv, secret_path);
    missing_id.oauth_client_id = None;
    assert!(Dispatcher::new(test_catalog(), missing_id).is_err());

    let mut scopes_only = DispatchConfig {
        base_url: Some(api_srv.url("/api")),
        oauth_scopes: vec!["read".to_string()],
        ..DispatchConfig::default()
    };
    scopes_only.allow_destination("127.0.0.1", Some(api_srv.port));
    assert!(Dispatcher::new(test_catalog(), scopes_only).is_err());

    assert_eq!(token_srv.accept_count(), 0);
    assert_eq!(api_srv.accept_count(), 0);
}

#[tokio::test]
async fn safe_reads_get_head_options_query_replay_at_most_once_after_401() {
    harnx_core::require_nextest();
    for (tool, expected_method) in [
        ("getItem", "GET"),
        ("headItem", "HEAD"),
        ("optionsItem", "OPTIONS"),
        ("queryItem", "QUERY"),
    ] {
        let token_srv = MockRecorder::spawn_http(sequential_token_responder("safe-", None)).await;
        let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
        let (_dir, secret_path) = write_secret_file(CLIENT_SECRET);
        let dispatcher = Dispatcher::new(
            auth_catalog(expected_method == "QUERY"),
            oauth_config(&token_srv, &api_srv, secret_path),
        )
        .unwrap();

        api_srv.enqueue(PlannedResponse::json(
            "401 Unauthorized",
            vec![],
            r#"{"msg":"stale"}"#,
        ));
        api_srv.enqueue(PlannedResponse::json(
            "200 OK",
            vec![],
            r#"{"replayed":true}"#,
        ));

        let res = invoke_ok(&dispatcher, tool, item_args("9")).await;
        assert_eq!(
            res["status"],
            json!(200),
            "method {expected_method} should succeed on replay"
        );
        assert_eq!(
            token_srv.request_count(),
            2,
            "{expected_method} should exchange twice"
        );

        let reqs = api_srv.requests();
        assert_eq!(
            reqs.len(),
            2,
            "{expected_method} should send initial + 1 replay"
        );
        assert_eq!(reqs[0].method, expected_method);
        assert_eq!(reqs[0].header("authorization"), Some("Bearer safe-1"));
        assert_eq!(reqs[1].method, expected_method);
        assert_eq!(reqs[1].header("authorization"), Some("Bearer safe-2"));
    }
}

#[tokio::test]
async fn second_401_stops_safe_read_then_next_call_acquires_fresh_token() {
    harnx_core::require_nextest();
    let token_srv = MockRecorder::spawn_http(sequential_token_responder("double-", None)).await;
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let (_dir, secret_path) = write_secret_file(CLIENT_SECRET);
    let dispatcher = Dispatcher::new(
        test_catalog(),
        oauth_config(&token_srv, &api_srv, secret_path),
    )
    .unwrap();

    api_srv.enqueue(PlannedResponse::json(
        "401 Unauthorized",
        vec![],
        r#"{"echo":"double-1"}"#,
    ));
    api_srv.enqueue(PlannedResponse::json(
        "401 Unauthorized",
        vec![],
        r#"{"echo":"double-2"}"#,
    ));

    let err = invoke_recoverable(&dispatcher, "getItem", item_args("1")).await;
    assert_eq!(err["error"]["kind"], json!("http_error"));
    assert_eq!(err["error"]["status"], json!(401));
    assert_no_sentinels(
        "second 401",
        &err.to_string(),
        &["double-1", "double-2", CLIENT_SECRET],
    );

    assert_eq!(token_srv.request_count(), 2);
    assert_eq!(api_srv.request_count(), 2, "must stop after 1 replay");

    let recovered = invoke_ok(&dispatcher, "getItem", item_args("2")).await;
    assert_eq!(recovered["status"], json!(200));
    assert_eq!(
        token_srv.request_count(),
        3,
        "next call must acquire fresh token"
    );
    assert_eq!(
        api_srv.requests()[2].header("authorization"),
        Some("Bearer double-3")
    );
}

#[tokio::test]
async fn mutations_post_put_delete_patch_never_replay_on_401_and_next_call_uses_fresh_token() {
    harnx_core::require_nextest();
    for (tool, expected_method, args) in [
        ("createItem", "POST", json!({"body": {"name": "a"}})),
        ("replaceItem", "PUT", body_args("1")),
        ("deleteItem", "DELETE", item_args("1")),
        ("patchItem", "PATCH", body_args("1")),
    ] {
        let token_srv = MockRecorder::spawn_http(sequential_token_responder("mut-", None)).await;
        let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
        let (_dir, secret_path) = write_secret_file(CLIENT_SECRET);
        let dispatcher = Dispatcher::new(
            test_catalog(),
            oauth_config(&token_srv, &api_srv, secret_path),
        )
        .unwrap();

        api_srv.enqueue(PlannedResponse::json(
            "401 Unauthorized",
            vec![],
            r#"{"error":"mut-1"}"#,
        ));
        let err = invoke_recoverable(&dispatcher, tool, args).await;
        assert_eq!(err["error"]["kind"], json!("http_error"));
        assert_eq!(err["error"]["status"], json!(401));
        assert_no_sentinels("mutation 401", &err.to_string(), &["mut-1", CLIENT_SECRET]);

        assert_eq!(
            api_srv.request_count(),
            1,
            "mutation {expected_method} must never replay on 401"
        );
        assert_eq!(api_srv.requests()[0].method, expected_method);
        assert_eq!(token_srv.request_count(), 1);

        let next = invoke_ok(&dispatcher, "getItem", item_args("2")).await;
        assert_eq!(next["status"], json!(200));
        assert_eq!(
            token_srv.request_count(),
            2,
            "retired token forces fresh exchange"
        );
        assert_eq!(
            api_srv.requests()[1].header("authorization"),
            Some("Bearer mut-2")
        );
    }
}

#[tokio::test]
async fn http_403_and_5xx_never_replay_or_refresh_even_on_safe_methods() {
    harnx_core::require_nextest();
    let token_srv = MockRecorder::spawn_http(sequential_token_responder("err-", None)).await;
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let (_dir, secret_path) = write_secret_file(CLIENT_SECRET);
    let dispatcher = Dispatcher::new(
        test_catalog(),
        oauth_config(&token_srv, &api_srv, secret_path),
    )
    .unwrap();

    for (status_line, code, tool) in [
        ("403 Forbidden", 403, "getItem"),
        ("500 Internal Server Error", 500, "getItem"),
        ("502 Bad Gateway", 502, "headItem"),
        ("503 Service Unavailable", 503, "optionsItem"),
    ] {
        api_srv.enqueue(PlannedResponse::json(
            status_line,
            vec![],
            r#"{"fail":true}"#,
        ));
        let before_reqs = api_srv.request_count();
        let err = invoke_recoverable(&dispatcher, tool, item_args("5")).await;
        assert_eq!(err["error"]["kind"], json!("http_error"));
        assert_eq!(err["error"]["status"], json!(code));
        assert_eq!(
            api_srv.request_count(),
            before_reqs + 1,
            "no replay on {code}"
        );
        assert_eq!(token_srv.request_count(), 1, "no token refresh on {code}");
    }
}

#[tokio::test]
async fn dropped_connection_never_retries_even_on_get() {
    harnx_core::require_nextest();
    let token_srv = MockRecorder::spawn_http(sequential_token_responder("drop-", None)).await;
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let (_dir, secret_path) = write_secret_file(CLIENT_SECRET);
    let dispatcher = Dispatcher::new(
        test_catalog(),
        oauth_config(&token_srv, &api_srv, secret_path),
    )
    .unwrap();

    api_srv.enqueue(PlannedResponse::DropAfterRead);
    let err = invoke_recoverable(&dispatcher, "getItem", item_args("1")).await;
    assert_eq!(err["error"]["kind"], json!("transport_error"));
    assert!(err["error"]["status"].is_null());
    assert_eq!(
        api_srv.request_count(),
        1,
        "dropped connection must not retry"
    );
    assert_eq!(api_srv.accept_count(), 1);
    assert_eq!(token_srv.request_count(), 1);
}

#[tokio::test]
async fn static_bearer_and_fixed_authorization_never_retry_on_401() {
    harnx_core::require_nextest();
    for use_bearer in [true, false] {
        let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
        api_srv.enqueue(PlannedResponse::json(
            "401 Unauthorized",
            vec![],
            r#"{"denied":true}"#,
        ));

        let mut config = DispatchConfig {
            base_url: Some(api_srv.url("/api")),
            ..DispatchConfig::default()
        };
        config.allow_destination("127.0.0.1", Some(api_srv.port));
        if use_bearer {
            config.bearer_token = Some(STATIC_BEARER.to_string());
        } else {
            config
                .headers
                .push(format!("Authorization: Bearer {STATIC_BEARER}"));
        }

        let dispatcher = Dispatcher::new(test_catalog(), config).unwrap();
        let err = invoke_recoverable(&dispatcher, "getItem", item_args("1")).await;
        assert_eq!(err["error"]["kind"], json!("http_error"));
        assert_eq!(err["error"]["status"], json!(401));
        assert_eq!(
            api_srv.request_count(),
            1,
            "static auth must never retry 401"
        );
    }
}

#[tokio::test]
async fn oauth_redacts_sentinels_across_json_text_errors_headers_and_location() {
    harnx_core::require_nextest();
    let trace = capture_transport_trace();
    let token_srv =
        MockRecorder::spawn_http(Arc::new(|_req| token_json(TOKEN_RETIRED, None))).await;
    token_srv.enqueue(token_json(TOKEN_RETIRED, None));
    token_srv.enqueue(token_json(TOKEN_CURRENT, None));

    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let (_dir, secret_path) = write_secret_file(CLIENT_SECRET);
    let mut config = oauth_config(&token_srv, &api_srv, secret_path);
    config.headers.push(custom_auth_header());
    let dispatcher = Dispatcher::new(test_catalog(), config).unwrap();

    // Rotate TOKEN_RETIRED -> TOKEN_CURRENT via a single 401 on GET.
    api_srv.enqueue(PlannedResponse::json(
        "401 Unauthorized",
        vec![],
        r#"{"stale":true}"#,
    ));
    api_srv.enqueue(PlannedResponse::json("200 OK", vec![], r#"{"warm":true}"#));
    invoke_ok(&dispatcher, "getItem", item_args("0")).await;

    let sentinels = [
        TOKEN_CURRENT,
        TOKEN_RETIRED,
        CLIENT_SECRET,
        CUSTOM_HEADER_VALUE,
    ];
    let combined = format!(
        "cur={TOKEN_CURRENT} ret={TOKEN_RETIRED} sec={CLIENT_SECRET} hdr={CUSTOM_HEADER_VALUE} keep=ordinary-data-ok"
    );

    // 1. Success JSON + sensitive response headers
    let json_body = json!({
        "echo": combined,
        "form_sec": url::form_urlencoded::byte_serialize(CLIENT_SECRET.as_bytes()).collect::<String>(),
        "pct_cur": percent_encoding::utf8_percent_encode(TOKEN_CURRENT, percent_encoding::NON_ALPHANUMERIC).to_string(),
        "ordinary": "ordinary-json-ok"
    })
    .to_string();
    api_srv.enqueue(PlannedResponse::json(
        "200 OK",
        vec![
            ("X-Request-Id", "req-first"),
            ("X-Correlation-Id", TOKEN_CURRENT),
            ("X-Request-Id", "req-second"),
            ("Set-Cookie", &format!("sid={TOKEN_CURRENT}")),
            ("Www-Authenticate", &format!("Bearer error={TOKEN_RETIRED}")),
            ("Authorization", &format!("Bearer {CLIENT_SECRET}")),
        ],
        json_body,
    ));
    let json_env = invoke_ok(&dispatcher, "getItem", item_args("1")).await;
    assert_eq!(json_env["status"], json!(200));
    assert_eq!(json_env["body_encoding"], json!("json"));
    assert_eq!(json_env["body"]["ordinary"], json!("ordinary-json-ok"));
    assert_eq!(
        json_env["headers"]["content-type"],
        json!("application/json")
    );
    assert_eq!(json_env["headers"]["x-request-id"], json!("req-first"));
    assert_eq!(json_env["headers"]["x-correlation-id"], "[redacted]");
    assert!(json_env["headers"].get("set-cookie").is_none());
    assert!(json_env["headers"].get("www-authenticate").is_none());
    assert!(json_env["headers"].get("authorization").is_none());
    assert_no_sentinels("oauth success json", &json_env.to_string(), &sentinels);

    // 2. Success text
    api_srv.enqueue(PlannedResponse::text("200 OK", vec![], combined.clone()));
    let text_env = invoke_ok(&dispatcher, "getItem", item_args("2")).await;
    assert_eq!(text_env["body_encoding"], json!("text"));
    assert!(text_env["body"]
        .as_str()
        .unwrap()
        .contains("ordinary-data-ok"));
    assert_no_sentinels("oauth success text", &text_env.to_string(), &sentinels);

    assert_sanitized_oauth_redirects(&api_srv, &dispatcher, &sentinels).await;

    // 4. Error 400 JSON & 500 text echoing sentinels
    api_srv.enqueue(PlannedResponse::json(
        "400 Bad Request",
        vec![],
        json!({"error": combined}).to_string(),
    ));
    let err_400 = invoke_recoverable(&dispatcher, "getItem", item_args("5")).await;
    assert_eq!(err_400["error"]["status"], json!(400));
    assert_no_sentinels("oauth 400 error", &err_400.to_string(), &sentinels);

    api_srv.enqueue(PlannedResponse::text(
        "500 Internal Server Error",
        vec![],
        combined,
    ));
    let err_500 = invoke_recoverable(&dispatcher, "getItem", item_args("6")).await;
    assert_eq!(err_500["error"]["status"], json!(500));
    assert_no_sentinels("oauth 500 error", &err_500.to_string(), &sentinels);
    assert_transport_trace(&trace, &sentinels);
}

async fn assert_sanitized_oauth_redirects(
    api_srv: &MockRecorder,
    dispatcher: &Dispatcher,
    sentinels: &[&str],
) {
    // 3. 303 Location with userinfo/query/fragment & unparseable Location
    let parseable_loc = format!(
        "https://user:{}@files.example.com/dl/42?sig={TOKEN_RETIRED}#frag={}",
        encoded(CLIENT_SECRET),
        encoded(CUSTOM_HEADER_VALUE)
    );
    api_srv.enqueue(PlannedResponse::empty(
        "303 See Other",
        vec![("Location", &parseable_loc)],
    ));
    let loc_env = invoke_ok(dispatcher, "getItem", item_args("3")).await;
    assert_eq!(loc_env["status"], json!(303));
    assert_eq!(
        loc_env["headers"]["location"],
        json!("https://files.example.com/dl/42")
    );
    assert_no_sentinels("oauth 303 location", &loc_env.to_string(), sentinels);

    let bad_loc = format!("http://[::1/bad/{TOKEN_CURRENT}/{CLIENT_SECRET}");
    api_srv.enqueue(PlannedResponse::empty(
        "303 See Other",
        vec![("Location", &bad_loc)],
    ));
    let bad_loc_env = invoke_ok(dispatcher, "getItem", item_args("4")).await;
    assert_eq!(bad_loc_env["status"], json!(303));
    assert_no_sentinels(
        "oauth invalid location",
        &bad_loc_env.to_string(),
        sentinels,
    );
    assert!(!bad_loc_env.to_string().contains("[::1/bad"));
}

#[tokio::test]
async fn static_bearer_and_custom_header_sentinels_redacted_across_json_text_errors_and_location() {
    harnx_core::require_nextest();
    let trace = capture_transport_trace();
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let mut config = DispatchConfig {
        base_url: Some(api_srv.url("/api")),
        bearer_token: Some(STATIC_BEARER.to_string()),
        headers: vec![custom_auth_header()],
        ..DispatchConfig::default()
    };
    config.allow_destination("127.0.0.1", Some(api_srv.port));
    let dispatcher = Dispatcher::new(test_catalog(), config).unwrap();

    let sentinels = [STATIC_BEARER, CUSTOM_HEADER_VALUE];
    let combined =
        format!("bearer={STATIC_BEARER} custom={CUSTOM_HEADER_VALUE} ok=ordinary-static");

    api_srv.enqueue(PlannedResponse::json(
        "200 OK",
        vec![(
            "Location",
            &format!(
                "https://u:{}@api.example.com/r/1?k={}#f",
                encoded(STATIC_BEARER),
                encoded(CUSTOM_HEADER_VALUE)
            ),
        )],
        json!({"echo": combined, "keep": "ordinary-json"}).to_string(),
    ));
    let json_env = invoke_ok(&dispatcher, "getItem", item_args("1")).await;
    assert_eq!(json_env["body"]["keep"], json!("ordinary-json"));
    assert_eq!(
        json_env["headers"]["location"],
        json!("https://api.example.com/r/1")
    );
    assert_no_sentinels("bearer json", &json_env.to_string(), &sentinels);

    api_srv.enqueue(PlannedResponse::text("200 OK", vec![], combined.clone()));
    let text_env = invoke_ok(&dispatcher, "getItem", item_args("2")).await;
    assert!(text_env["body"]
        .as_str()
        .unwrap()
        .contains("ordinary-static"));
    assert_no_sentinels("bearer text", &text_env.to_string(), &sentinels);

    api_srv.enqueue(PlannedResponse::json(
        "502 Bad Gateway",
        vec![(
            "Location",
            &format!("https://api.example.com/err/{STATIC_BEARER}?x=1"),
        )],
        json!({"detail": combined}).to_string(),
    ));
    let err_502 = invoke_recoverable(&dispatcher, "getItem", item_args("3")).await;
    assert_eq!(err_502["error"]["status"], json!(502));
    assert_no_sentinels("bearer error", &err_502.to_string(), &sentinels);
    assert_transport_trace(&trace, &sentinels);
}

#[derive(Clone, Default)]
struct TraceWriter(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for TraceWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        std::io::stderr().write_all(bytes)?;
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stderr().flush()
    }
}

fn capture_transport_trace() -> TraceWriter {
    let output = TraceWriter::default();
    let writer = output.clone();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .init();
    tracing::trace!("dispatcher trace capture enabled");
    output
}

fn assert_transport_trace(output: &TraceWriter, sentinels: &[&str]) {
    tracing::trace!("dispatcher trace capture complete");
    let bytes = output.0.lock().unwrap();
    let captured = std::str::from_utf8(&bytes).unwrap();
    assert!(captured.contains("dispatcher trace capture enabled"));
    assert!(captured.contains("dispatcher trace capture complete"));
    assert_no_sentinels("trace output mirrored to stderr", captured, sentinels);
}

#[tokio::test]
async fn dispatcher_ignores_ambient_proxy_and_never_follows_api_or_token_redirects() {
    harnx_core::require_nextest();
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", proxy_listener.local_addr().unwrap());
    let leak_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let leak_url = format!("http://{}/steal", leak_listener.local_addr().unwrap());

    std::env::set_var("HTTP_PROXY", &proxy_url);
    std::env::set_var("HTTPS_PROXY", &proxy_url);

    let token_srv = MockRecorder::spawn_http(sequential_token_responder("pxy-", None)).await;
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let (_dir, secret_path) = write_secret_file(CLIENT_SECRET);
    let dispatcher = Dispatcher::new(
        test_catalog(),
        oauth_config(&token_srv, &api_srv, secret_path.clone()),
    )
    .unwrap();

    api_srv.enqueue(PlannedResponse::empty(
        "307 Temporary Redirect",
        vec![("Location", &leak_url)],
    ));
    let redir_env = invoke_ok(&dispatcher, "getItem", item_args("1")).await;
    assert_eq!(redir_env["status"], json!(307));
    assert_listener_untouched(&leak_listener).await;
    assert_listener_untouched(&proxy_listener).await;

    let redir_token_srv = MockRecorder::spawn_http(Arc::new(move |_| {
        PlannedResponse::empty("307 Temporary Redirect", vec![("Location", &leak_url)])
    }))
    .await;
    let api_srv2 = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let dispatcher2 = Dispatcher::new(
        test_catalog(),
        oauth_config(&redir_token_srv, &api_srv2, secret_path),
    )
    .unwrap();
    let err = invoke_recoverable(&dispatcher2, "getItem", item_args("1")).await;
    assert_no_sentinels("token redirect", &err.to_string(), &[CLIENT_SECRET]);
    assert_eq!(api_srv2.accept_count(), 0);
    assert_listener_untouched(&leak_listener).await;
    assert_listener_untouched(&proxy_listener).await;

    std::env::remove_var("HTTP_PROXY");
    std::env::remove_var("HTTPS_PROXY");
}

#[tokio::test]
async fn matching_custom_ca_and_client_identity_reach_both_token_and_api() {
    harnx_core::require_nextest();
    let tls = TlsFixture::generate();
    let token_srv = MockRecorder::spawn_https(
        tls.acceptor(true),
        sequential_token_responder("mtls-", None),
    )
    .await;
    let api_srv = MockRecorder::spawn_https(tls.acceptor(true), Arc::new(ok_json_echo)).await;
    let (_dir, secret_path) = write_secret_file(CLIENT_SECRET);

    let mut config = oauth_config(&token_srv, &api_srv, secret_path);
    config.tls_ca = Some(tls.ca.clone());
    config.tls_cert = Some(tls.cert.clone());
    config.tls_key = Some(tls.key.clone());

    let dispatcher = Dispatcher::new(test_catalog(), config).unwrap();
    let res = invoke_ok(&dispatcher, "getItem", item_args("7")).await;
    assert_eq!(res["status"], json!(200));
    assert_eq!(token_srv.peer_certs_seen(), vec![true]);
    assert_eq!(api_srv.peer_certs_seen(), vec![true]);
    assert_eq!(
        api_srv.requests()[0].header("authorization"),
        Some("Bearer mtls-1")
    );
}

#[tokio::test]
async fn missing_client_identity_fails_mtls_handshake_safely() {
    harnx_core::require_nextest();
    let tls = TlsFixture::generate();
    let token_srv = MockRecorder::spawn_https(
        tls.acceptor(true),
        sequential_token_responder("mtls-fail-", None),
    )
    .await;
    let api_srv = MockRecorder::spawn_https(tls.acceptor(true), Arc::new(ok_json_echo)).await;
    let (_dir, secret_path) = write_secret_file(CLIENT_SECRET);

    let mut config = oauth_config(&token_srv, &api_srv, secret_path);
    config.tls_ca = Some(tls.ca.clone());
    let dispatcher = Dispatcher::new(test_catalog(), config).unwrap();

    let err = invoke_recoverable(&dispatcher, "getItem", item_args("7")).await;
    assert_no_sentinels("mtls failure", &err.to_string(), &[CLIENT_SECRET]);
    assert_eq!(token_srv.request_count(), 0);
    assert_eq!(api_srv.request_count(), 0);
}

#[tokio::test]
async fn tls_verification_remains_enabled_even_when_insecure_is_true() {
    harnx_core::require_nextest();
    let tls = TlsFixture::generate();
    let token_srv = MockRecorder::spawn_https(
        tls.acceptor(false),
        sequential_token_responder("tls-insecure-", None),
    )
    .await;
    let api_srv = MockRecorder::spawn_https(tls.acceptor(false), Arc::new(ok_json_echo)).await;
    let (_dir, secret_path) = write_secret_file(CLIENT_SECRET);

    // 1. OAuth token endpoint rejects untrusted CA even with insecure=true
    let mut oauth_cfg = oauth_config(&token_srv, &api_srv, secret_path);
    oauth_cfg.insecure = true;
    let oauth_dispatcher = Dispatcher::new(test_catalog(), oauth_cfg).unwrap();
    let oauth_err = invoke_recoverable(&oauth_dispatcher, "getItem", item_args("1")).await;
    assert_no_sentinels(
        "insecure tls oauth",
        &oauth_err.to_string(),
        &[CLIENT_SECRET],
    );
    assert_eq!(
        token_srv.request_count(),
        0,
        "TLS must reject untrusted token CA"
    );
    assert_eq!(api_srv.request_count(), 0);

    // 2. Static bearer API endpoint rejects untrusted CA even with insecure=true
    let mut static_cfg = DispatchConfig {
        base_url: Some(api_srv.url("/api")),
        bearer_token: Some(STATIC_BEARER.to_string()),
        insecure: true,
        ..DispatchConfig::default()
    };
    static_cfg.allow_destination("127.0.0.1", Some(api_srv.port));
    let static_dispatcher = Dispatcher::new(test_catalog(), static_cfg).unwrap();
    let static_err = invoke_recoverable(&static_dispatcher, "getItem", item_args("1")).await;
    assert_eq!(static_err["error"]["kind"], json!("transport_error"));
    assert_no_sentinels(
        "insecure tls static",
        &static_err.to_string(),
        &[STATIC_BEARER],
    );
    assert_eq!(
        api_srv.request_count(),
        0,
        "TLS must reject untrusted API CA"
    );
}

#[tokio::test]
async fn destination_policy_blocks_unpermitted_loopback_and_metadata_before_connecting() {
    harnx_core::require_nextest();
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;

    let unpermitted = DispatchConfig {
        base_url: Some(api_srv.url("/api")),
        bearer_token: Some(STATIC_BEARER.to_string()),
        ..DispatchConfig::default()
    };
    assert!(Dispatcher::new(test_catalog(), unpermitted).is_err());

    let mut wrong_port = DispatchConfig {
        base_url: Some(api_srv.url("/api")),
        bearer_token: Some(STATIC_BEARER.to_string()),
        ..DispatchConfig::default()
    };
    wrong_port.allow_destination("127.0.0.1", Some(api_srv.port.saturating_add(1)));
    assert!(Dispatcher::new(test_catalog(), wrong_port).is_err());

    let mut metadata = DispatchConfig {
        base_url: Some("http://169.254.169.254/latest".to_string()),
        bearer_token: Some(STATIC_BEARER.to_string()),
        insecure: true,
        ..DispatchConfig::default()
    };
    metadata.allow_destination("169.254.169.254", None);
    assert!(Dispatcher::new(test_catalog(), metadata).is_err());

    assert_eq!(api_srv.accept_count(), 0);
}
