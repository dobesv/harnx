//! In-process acceptance for the opt-in trusted identity headers
//! (`--session-id-header` / `--user-id-header`): trusted value sources,
//! omission when absent, schema reservation, prohibited model supply, TRACE
//! policy, OAuth replay, header-budget enforcement and startup validation.

use std::{path::PathBuf, sync::Arc};

use crate::dispatch_auth::{
    oauth_config, ok_json_echo, sequential_token_responder, write_secret_file,
};
use crate::dispatch_recorder::MockRecorder;
use harnx_core::require_nextest;
use harnx_openapi_tools::dispatch::{DispatchConfig, Dispatcher};
use harnx_openapi_tools::{Catalog, SpecDocument};
use harnx_toolset::{SessionRef, ToolInvocation, ToolInvocationContext, ToolInvokeError, Toolset};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

const SESSION_HEADER: &str = "X-Harnx-Session";
const USER_HEADER: &str = "X-Harnx-User";
const STATIC_BEARER: &str = "tok-identity-static";

/// `getItem` declares both identity names as header parameters (the session
/// one required, the user one optional) plus an ordinary optional header,
/// and the catalog carries a TRACE operation. Each test configures the
/// identity flags it needs.
fn identity_catalog() -> Catalog {
    let doc = SpecDocument::from_value(json!({
        "openapi": "3.0.3",
        "info": {"title": "Identity Test API", "version": "1.0.0"},
        "paths": {
            "/items/{id}": {
                "parameters": [
                    {"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}
                ],
                "get": {
                    "operationId": "getItem",
                    "parameters": [
                        {"name": "X-Harnx-Session", "in": "header", "required": true, "schema": {"type": "string"}},
                        {"name": "X-Harnx-User", "in": "header", "schema": {"type": "string"}},
                        {"name": "X-Keep", "in": "header", "schema": {"type": "string"}}
                    ],
                    "responses": {"200": {"description": "ok"}}
                }
            },
            "/trace": {
                "trace": {
                    "operationId": "traceRequest",
                    "responses": {"200": {"description": "ok"}}
                }
            }
        }
    }))
    .unwrap();
    Catalog::build(&doc, "identityapi").unwrap()
}

/// A catalog whose spec supplies an API key through the session identity
/// header name: the name is a spec-declared credential slot.
fn credential_catalog() -> Catalog {
    let doc = SpecDocument::from_value(json!({
        "openapi": "3.0.3",
        "info": {"title": "Credential Slot API", "version": "1.0.0"},
        "components": {"securitySchemes": {
            "key": {"type": "apiKey", "in": "header", "name": "X-Harnx-Session"}
        }},
        "paths": {
            "/safe": {
                "get": {
                    "operationId": "safeOperation",
                    "security": [{"key": []}],
                    "responses": {"200": {"description": "ok"}}
                }
            }
        }
    }))
    .unwrap();
    Catalog::build(&doc, "credapi").unwrap()
}

fn identity_config(
    api: &MockRecorder,
    session: Option<&str>,
    user: Option<&str>,
) -> DispatchConfig {
    let mut config = DispatchConfig {
        base_url: Some(api.url("/api")),
        bearer_token: Some(STATIC_BEARER.to_string()),
        session_id_header: session.map(String::from),
        user_id_header: user.map(String::from),
        ..DispatchConfig::default()
    };
    config.allow_destination("127.0.0.1", Some(api.port));
    config
}

/// A context-bearing invocation shaped like the toolset server's: identity
/// comes from `invoking_session.session_id` (the local id) and `user_id`.
fn invocation(
    tool: &str,
    args: Value,
    session: Option<&str>,
    user: Option<&str>,
) -> ToolInvocation {
    ToolInvocation {
        tool: tool.to_string(),
        args,
        context: ToolInvocationContext {
            invoking_session: session.map(|id| SessionRef {
                agent: Some("pantheon/athena".to_string()),
                session_id: id.to_string(),
            }),
            user_id: user.map(String::from),
            ..Default::default()
        },
        cancel: CancellationToken::new(),
    }
}

async fn invoke_context_ok(dispatcher: &Dispatcher, invocation: ToolInvocation) -> Value {
    let tool = invocation.tool.clone();
    Toolset::invoke_with_context(dispatcher, invocation)
        .await
        .unwrap_or_else(|err| panic!("{tool} unexpectedly failed: {err}"))
}

async fn invoke_context_recoverable(dispatcher: &Dispatcher, invocation: ToolInvocation) -> Value {
    let err = Toolset::invoke_with_context(dispatcher, invocation)
        .await
        .expect_err("expected recoverable error");
    let ToolInvokeError::Recoverable(raw) = err else {
        panic!("expected ToolInvokeError::Recoverable, got {err:?}");
    };
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("non-JSON error payload {raw}: {e}"))
}

fn item_args(id: &str) -> Value {
    json!({"path": {"id": id}})
}

#[tokio::test]
async fn configured_identity_headers_carry_trusted_session_and_user_beside_auth() {
    require_nextest();
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let dispatcher = Dispatcher::new(
        identity_catalog(),
        identity_config(&api_srv, Some(SESSION_HEADER), Some(USER_HEADER)),
    )
    .unwrap();

    let envelope = invoke_context_ok(
        &dispatcher,
        invocation("getItem", item_args("1"), Some("ab12cd"), Some("alice")),
    )
    .await;
    assert_eq!(envelope["status"], json!(200));

    let requests = api_srv.requests();
    assert_eq!(requests.len(), 1, "one upstream request: {requests:?}");
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].header(SESSION_HEADER), Some("ab12cd"));
    assert_eq!(requests[0].header(USER_HEADER), Some("alice"));
    assert_eq!(
        requests[0].header("Authorization"),
        Some("Bearer tok-identity-static"),
        "identity must ride beside the operator credential, not replace it"
    );
}

#[tokio::test]
async fn missing_or_empty_identity_values_omit_the_headers_and_the_call_still_succeeds() {
    require_nextest();
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let dispatcher = Dispatcher::new(
        identity_catalog(),
        identity_config(&api_srv, Some(SESSION_HEADER), Some(USER_HEADER)),
    )
    .unwrap();

    // Absent context values (MCP-hosted shape): both headers omitted.
    let envelope = invoke_context_ok(
        &dispatcher,
        invocation("getItem", item_args("1"), None, None),
    )
    .await;
    assert_eq!(envelope["status"], json!(200));
    // Empty values: omitted, never sent as an empty header.
    let envelope = invoke_context_ok(
        &dispatcher,
        invocation("getItem", item_args("2"), Some(""), Some("")),
    )
    .await;
    assert_eq!(envelope["status"], json!(200));
    // Plain invoke shares the same path with no identity at all.
    let envelope = Toolset::invoke(
        &dispatcher,
        "getItem",
        item_args("3"),
        CancellationToken::new(),
    )
    .await
    .unwrap_or_else(|err| panic!("plain invoke unexpectedly failed: {err}"));
    assert_eq!(envelope["status"], json!(200));

    for request in api_srv.requests() {
        assert!(request.header(SESSION_HEADER).is_none());
        assert!(request.header(USER_HEADER).is_none());
    }
    assert_eq!(api_srv.request_count(), 3);
}

#[tokio::test]
async fn without_flags_no_identity_is_injected_even_with_context_present() {
    require_nextest();
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let dispatcher =
        Dispatcher::new(identity_catalog(), identity_config(&api_srv, None, None)).unwrap();

    // Without the flags the spec-declared X-Harnx-Session parameter stays an
    // ordinary required header the model must supply, and the trusted session
    // id never overwrites or joins it.
    let args = json!({
        "path": {"id": "1"},
        "headers": {"X-Harnx-Session": "model-supplied"}
    });
    let envelope = invoke_context_ok(
        &dispatcher,
        invocation("getItem", args, Some("ab12cd"), Some("alice")),
    )
    .await;
    assert_eq!(envelope["status"], json!(200));
    let requests = api_srv.requests();
    assert_eq!(
        requests[0].header(SESSION_HEADER),
        Some("model-supplied"),
        "ordinary spec header behavior must be unchanged"
    );
    assert!(requests[0].header(USER_HEADER).is_none());
}

/// `--user-id-header` alone: the user slot is fully functional without a
/// session flag — schema reservation, trusted injection, mixed-case model
/// rejection, and TRACE blocked with no values on the call.
#[tokio::test]
async fn user_only_configuration_injects_reserves_and_blocks_trace() {
    require_nextest();
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let dispatcher = Dispatcher::new(
        identity_catalog(),
        identity_config(&api_srv, None, Some(USER_HEADER)),
    )
    .unwrap();

    // Schema omission: the user identity name is reserved from the model,
    // while the session name (unclaimed here) stays an ordinary required
    // parameter the call must supply.
    let tool = Toolset::tools(&dispatcher)
        .into_iter()
        .find(|tool| tool.name == "getItem")
        .expect("getItem published");
    let headers = &tool.input_schema["properties"]["headers"];
    assert!(
        headers["properties"].get("X-Harnx-User").is_none(),
        "the user identity name must be reserved: {headers}"
    );
    assert!(
        headers["properties"].get("X-Harnx-Session").is_some(),
        "the session name stays model-visible without its flag: {headers}"
    );

    // Trusted injection: only the user header, from `user_id`.
    let args = json!({
        "path": {"id": "1"},
        "headers": {"X-Harnx-Session": "model-supplied"}
    });
    let envelope = invoke_context_ok(
        &dispatcher,
        invocation("getItem", args, Some("ab12cd"), Some("alice")),
    )
    .await;
    assert_eq!(envelope["status"], json!(200));
    let requests = api_srv.requests();
    assert_eq!(requests[0].header(USER_HEADER), Some("alice"));
    assert_eq!(
        requests[0].header(SESSION_HEADER),
        Some("model-supplied"),
        "without its flag the session name carries the model-supplied spec \
         value, never the trusted session id"
    );

    // Mixed-case model rejection of the user identity name.
    let sent_before = api_srv.request_count();
    for casing in ["X-Harnx-User", "x-harnx-user", "X-HARNX-USER"] {
        let args = json!({
            "path": {"id": "2"},
            "headers": {"X-Harnx-Session": "model-supplied", casing: "forged-user-id"}
        });
        let error = invoke_context_recoverable(
            &dispatcher,
            invocation("getItem", args, None, Some("alice")),
        )
        .await;
        assert_eq!(error["error"]["kind"], json!("invalid_input"), "{casing}");
    }
    assert_eq!(
        api_srv.request_count(),
        sent_before,
        "a model-supplied user identity header must never reach the API"
    );

    // TRACE blocked with no identity values on the call: the user flag alone
    // is the configuration predicate.
    let error = invoke_context_recoverable(
        &dispatcher,
        invocation("traceRequest", json!({}), None, None),
    )
    .await;
    assert_eq!(
        error["error"]["message"],
        json!("TRACE cannot send identity headers")
    );
}

#[tokio::test]
async fn claimed_required_spec_header_leaves_the_model_schema_and_uses_the_trusted_value() {
    require_nextest();
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let dispatcher = Dispatcher::new(
        identity_catalog(),
        identity_config(&api_srv, Some(SESSION_HEADER), None),
    )
    .unwrap();

    // The spec-declared required header is gone from the discovered schema:
    // the model cannot see or supply the identity slot.
    let tool = Toolset::tools(&dispatcher)
        .into_iter()
        .find(|tool| tool.name == "getItem")
        .expect("getItem published");
    let headers = &tool.input_schema["properties"]["headers"];
    assert!(
        headers["properties"].get("x-harnx-session").is_none()
            && headers["properties"].get("X-Harnx-Session").is_none(),
        "identity name must be reserved from the model schema: {headers}"
    );
    assert!(
        headers["properties"].get("X-Keep").is_some(),
        "ordinary header parameters stay model-visible: {headers}"
    );
    assert!(
        headers["required"]
            .as_array()
            .is_none_or(|required| !required.iter().any(|name| name
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case("x-harnx-session")))),
        "the required entry must be reserved too: {headers}"
    );

    // A clean call succeeds and carries the trusted local session id.
    let envelope = invoke_context_ok(
        &dispatcher,
        invocation("getItem", item_args("1"), Some("ab12cd"), None),
    )
    .await;
    assert_eq!(envelope["status"], json!(200));
    assert_eq!(api_srv.requests()[0].header(SESSION_HEADER), Some("ab12cd"));

    // Without a session in the context the header is omitted and the request
    // is still sent, even though the spec marked the parameter required.
    let envelope = invoke_context_ok(
        &dispatcher,
        invocation("getItem", item_args("2"), None, None),
    )
    .await;
    assert_eq!(envelope["status"], json!(200), "omission is not an error");
    assert!(
        api_srv.requests()[1].header(SESSION_HEADER).is_none(),
        "the request must still be sent without the identity header"
    );
}

#[tokio::test]
async fn model_supplied_identity_header_is_rejected_before_any_api_request() {
    require_nextest();
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let dispatcher = Dispatcher::new(
        identity_catalog(),
        identity_config(&api_srv, Some(SESSION_HEADER), Some(USER_HEADER)),
    )
    .unwrap();

    for casing in ["X-Harnx-Session", "x-harnx-session", "X-HARNX-SESSION"] {
        let args = json!({
            "path": {"id": "1"},
            "headers": {casing: "forged-session-id"}
        });
        // With context identity available...
        let error = invoke_context_recoverable(
            &dispatcher,
            invocation("getItem", args.clone(), Some("ab12cd"), Some("alice")),
        )
        .await;
        assert_eq!(error["error"]["kind"], json!("invalid_input"), "{casing}");
        // ...and without any context identity: never stripped and sent.
        let error =
            invoke_context_recoverable(&dispatcher, invocation("getItem", args, None, None)).await;
        assert_eq!(error["error"]["kind"], json!("invalid_input"), "{casing}");
    }
    assert_eq!(
        api_srv.request_count(),
        0,
        "a model-supplied identity header must never reach the API"
    );
}

#[tokio::test]
async fn identity_header_startup_errors_name_the_flag_and_the_header() {
    require_nextest();
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let base = || identity_config(&api_srv, None, None);

    // Invalid header name: the diagnostic names the flag and the reason
    // without echoing the raw argv value.
    const BAD_NAME: &str = "Bad Header Name!";
    let mut config = base();
    config.session_id_header = Some(BAD_NAME.to_string());
    let error = Dispatcher::new(identity_catalog(), config)
        .err()
        .expect("identity configuration must fail");
    assert!(error.is_identity_header_config());
    let message = error.to_string();
    assert!(message.contains("--session-id-header"), "{message}");
    assert!(message.contains("valid HTTP header name"), "{message}");
    assert!(
        !message.contains(BAD_NAME),
        "malformed-name diagnostic leaked the raw flag value: {message}"
    );

    // Both flags naming the same header (case-insensitive).
    let mut config = base();
    config.session_id_header = Some("X-Id".to_string());
    config.user_id_header = Some("x-id".to_string());
    let error = Dispatcher::new(identity_catalog(), config)
        .err()
        .expect("identity configuration must fail");
    assert!(error.is_identity_header_config());
    let message = error.to_string();
    assert!(message.contains("--session-id-header"), "{message}");
    assert!(message.contains("--user-id-header"), "{message}");
    assert!(message.contains("x-id"), "{message}");

    // Collision with a fixed --header.
    let mut config = base();
    config.headers.push("X-Harnx-User: fixed".to_string());
    config.user_id_header = Some(USER_HEADER.to_string());
    let error = Dispatcher::new(identity_catalog(), config)
        .err()
        .expect("identity configuration must fail");
    assert!(error.is_identity_header_config());
    let message = error.to_string();
    assert!(message.contains("--user-id-header"), "{message}");
    assert!(message.contains("x-harnx-user"), "{message}");
    assert!(message.contains("fixed --header"), "{message}");

    // Collision with --allow-header.
    let mut config = base();
    config.allow_headers.push(USER_HEADER.to_string());
    config.user_id_header = Some(USER_HEADER.to_string());
    let error = Dispatcher::new(identity_catalog(), config)
        .err()
        .expect("identity configuration must fail");
    assert!(error.is_identity_header_config());
    let message = error.to_string();
    assert!(message.contains("--user-id-header"), "{message}");
    assert!(message.contains("x-harnx-user"), "{message}");
    assert!(message.contains("--allow-header"), "{message}");

    // The Authorization header.
    let mut config = base();
    config.user_id_header = Some("Authorization".to_string());
    let error = Dispatcher::new(identity_catalog(), config)
        .err()
        .expect("identity configuration must fail");
    assert!(error.is_identity_header_config());
    let message = error.to_string();
    assert!(message.contains("--user-id-header"), "{message}");
    assert!(message.contains("authorization"), "{message}");
    assert!(message.contains("reserved"), "{message}");

    // A blocked hop-by-hop / proxy header.
    let mut config = base();
    config.session_id_header = Some("X-Forwarded-For".to_string());
    let error = Dispatcher::new(identity_catalog(), config)
        .err()
        .expect("identity configuration must fail");
    assert!(error.is_identity_header_config());
    let message = error.to_string();
    assert!(message.contains("--session-id-header"), "{message}");
    assert!(message.contains("x-forwarded-for"), "{message}");
    assert!(message.contains("reserved"), "{message}");

    // Client-owned names: reqwest fills `accept` when vacant, and
    // `accept-encoding` whenever a compression feature is enabled (none is
    // in this workspace, so that half is preventive), so an ID-less call
    // could still send a client default under the identity slot.
    for client_owned in ["Accept", "accept-encoding"] {
        let mut config = base();
        config.user_id_header = Some(client_owned.to_string());
        let error = Dispatcher::new(identity_catalog(), config)
            .err()
            .expect("identity configuration must fail");
        assert!(error.is_identity_header_config());
        let message = error.to_string();
        assert!(message.contains("--user-id-header"), "{message}");
        assert!(
            message.contains(client_owned.to_ascii_lowercase().as_str()),
            "{message}"
        );
        assert!(message.contains("HTTP client"), "{message}");
    }

    // A spec-declared credential header slot.
    let mut config = base();
    config.session_id_header = Some(SESSION_HEADER.to_string());
    let error = Dispatcher::new(credential_catalog(), config)
        .err()
        .expect("identity configuration must fail");
    assert!(error.is_identity_header_config());
    let message = error.to_string();
    assert!(message.contains("--session-id-header"), "{message}");
    assert!(message.contains("x-harnx-session"), "{message}");
    assert!(message.contains("credential"), "{message}");

    // The startup validation never touches the network.
    assert_eq!(api_srv.accept_count(), 0);
}

/// The header-name length limit is rejected without echoing the raw flag
/// value — which could be a token pasted as the name.
#[tokio::test]
async fn identity_header_overlong_name_fails_without_echoing_it() {
    require_nextest();
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let overlong = format!("{}audit-trail", "h".repeat(256));
    let mut config = identity_config(&api_srv, None, None);
    config.user_id_header = Some(overlong);
    let error = Dispatcher::new(identity_catalog(), config)
        .err()
        .expect("identity configuration must fail");
    assert!(error.is_identity_header_config());
    let message = error.to_string();
    assert!(message.contains("--user-id-header"), "{message}");
    assert!(message.contains("header name limit"), "{message}");
    assert!(
        !message.contains("audit-trail") && !message.contains("hhhh"),
        "length-limit diagnostic leaked the raw flag value: {message}"
    );
    // The startup validation never touches the network.
    assert_eq!(api_srv.accept_count(), 0);
}

#[tokio::test]
async fn trace_is_blocked_while_identity_headers_are_configured_even_without_values() {
    require_nextest();
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let dispatcher = Dispatcher::new(
        identity_catalog(),
        identity_config(&api_srv, Some(SESSION_HEADER), None),
    )
    .unwrap();

    // No identity on the call: TRACE is blocked by the configuration alone.
    let error = invoke_context_recoverable(
        &dispatcher,
        invocation("traceRequest", json!({}), None, None),
    )
    .await;
    assert_eq!(error["error"]["kind"], json!("invalid_input"));
    assert_eq!(
        error["error"]["message"],
        json!("TRACE cannot send identity headers")
    );

    // With identity values present the same configuration predicate fires.
    let error = invoke_context_recoverable(
        &dispatcher,
        invocation("traceRequest", json!({}), Some("ab12cd"), None),
    )
    .await;
    assert_eq!(
        error["error"]["message"],
        json!("TRACE cannot send identity headers")
    );
    assert_eq!(
        api_srv.request_count(),
        0,
        "a blocked TRACE must never reach the API"
    );
}

#[tokio::test]
async fn oauth_replay_carries_identical_identity_headers_and_the_token_endpoint_carries_none() {
    require_nextest();
    let token_srv = MockRecorder::spawn_http(sequential_token_responder("idn-", None)).await;
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let (_dir, secret_path): (_, PathBuf) = write_secret_file(crate::dispatch_auth::CLIENT_SECRET);
    let mut config = oauth_config(&token_srv, &api_srv, secret_path);
    config.session_id_header = Some(SESSION_HEADER.to_string());
    config.user_id_header = Some(USER_HEADER.to_string());
    let dispatcher = Dispatcher::new(identity_catalog(), config).unwrap();

    api_srv.enqueue(crate::dispatch_recorder::PlannedResponse::json(
        "401 Unauthorized",
        vec![],
        r#"{"stale":true}"#,
    ));
    api_srv.enqueue(crate::dispatch_recorder::PlannedResponse::json(
        "200 OK",
        vec![],
        r#"{"replayed":true}"#,
    ));
    let envelope = invoke_context_ok(
        &dispatcher,
        invocation("getItem", item_args("1"), Some("ab12cd"), Some("alice")),
    )
    .await;
    assert_eq!(envelope["status"], json!(200), "GET must succeed on replay");

    // Initial and replayed API requests carry identical identity headers
    // with a changed bearer token.
    let api_requests = api_srv.requests();
    assert_eq!(
        api_requests.len(),
        2,
        "initial + 1 replay: {api_requests:?}"
    );
    assert_eq!(api_requests[0].header(SESSION_HEADER), Some("ab12cd"));
    assert_eq!(api_requests[0].header(USER_HEADER), Some("alice"));
    assert_eq!(api_requests[1].header(SESSION_HEADER), Some("ab12cd"));
    assert_eq!(api_requests[1].header(USER_HEADER), Some("alice"));
    assert_eq!(
        api_requests[0].header("authorization"),
        Some("Bearer idn-1")
    );
    assert_eq!(
        api_requests[1].header("authorization"),
        Some("Bearer idn-2")
    );

    // The OAuth token endpoint requests carry no identity headers.
    assert_eq!(token_srv.request_count(), 2);
    for token_request in token_srv.requests() {
        assert!(token_request.header(SESSION_HEADER).is_none());
        assert!(token_request.header(USER_HEADER).is_none());
    }
}

#[tokio::test]
async fn oversized_identity_value_fails_the_header_budget_before_any_api_io() {
    require_nextest();
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let dispatcher = Dispatcher::new(
        identity_catalog(),
        identity_config(&api_srv, Some(SESSION_HEADER), Some(USER_HEADER)),
    )
    .unwrap();

    // Well past the 16 KiB inline header budget, but a valid header value.
    let huge = "x".repeat(20 * 1024);
    let error = invoke_context_recoverable(
        &dispatcher,
        invocation("getItem", item_args("1"), None, Some(&huge)),
    )
    .await;
    assert_eq!(error["error"]["kind"], json!("limit_exceeded"));
    assert_eq!(
        error["error"]["message"],
        json!("HTTP headers exceed the inline header budget")
    );
    assert_eq!(
        api_srv.request_count(),
        0,
        "an over-budget identity value must fail before any API I/O"
    );
}

#[tokio::test]
async fn invalid_identity_value_is_omitted_with_a_value_free_warning() {
    require_nextest();
    let trace = capture_warn_trace();
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let dispatcher = Dispatcher::new(
        identity_catalog(),
        identity_config(&api_srv, Some(SESSION_HEADER), Some(USER_HEADER)),
    )
    .unwrap();

    // CR/LF cannot travel as an HTTP header value: the header is omitted,
    // the call still succeeds, and the warning names the header only.
    let forged = "alice\r\nX-Forged: yes";
    let envelope = invoke_context_ok(
        &dispatcher,
        invocation("getItem", item_args("1"), Some("ab12cd"), Some(forged)),
    )
    .await;
    assert_eq!(envelope["status"], json!(200));
    let requests = api_srv.requests();
    assert_eq!(requests[0].header(SESSION_HEADER), Some("ab12cd"));
    assert!(
        requests[0].header(USER_HEADER).is_none(),
        "an invalid value must be omitted, not sent"
    );

    let captured = trace.captured();
    assert!(
        captured.contains("x-harnx-user"),
        "the warning must name the header: {captured}"
    );
    assert!(
        !captured.contains("alice") && !captured.contains("X-Forged"),
        "the warning must not contain the value: {captured}"
    );
}

/// Values `HeaderValue::from_str` alone would accept — raw non-ASCII bytes,
/// surrounding whitespace, and whitespace-only values — are treated as
/// invalid: omitted with the same value-free warning, like fixed headers.
#[tokio::test]
async fn non_ascii_and_whitespace_padded_identity_values_are_omitted_with_value_free_warning() {
    require_nextest();
    let trace = capture_warn_trace();
    let api_srv = MockRecorder::spawn_http(Arc::new(ok_json_echo)).await;
    let dispatcher = Dispatcher::new(
        identity_catalog(),
        identity_config(&api_srv, Some(SESSION_HEADER), Some(USER_HEADER)),
    )
    .unwrap();

    for (session, user, session_sent, user_sent) in [
        // Raw non-ASCII bytes: `HeaderValue::from_str` alone would pass them.
        ("café", "alice", None, Some("alice")),
        // Surrounding whitespace on the value: omitted, not padded-trimmed.
        ("ab12cd", " alice@example.com ", Some("ab12cd"), None),
        // Whitespace-only value: omitted like empty, but with the warn.
        ("   ", "alice", None, Some("alice")),
        // Interior spaces are valid: the value travels verbatim, no warn.
        ("ab12cd", "Alice Smith", Some("ab12cd"), Some("Alice Smith")),
    ] {
        let envelope = invoke_context_ok(
            &dispatcher,
            invocation("getItem", item_args("1"), Some(session), Some(user)),
        )
        .await;
        assert_eq!(envelope["status"], json!(200), "omission is not an error");
        let requests = api_srv.requests();
        let last = requests.last().expect("request sent");
        assert_eq!(
            last.header(SESSION_HEADER),
            session_sent,
            "session value {session:?} handling"
        );
        assert_eq!(
            last.header(USER_HEADER),
            user_sent,
            "user value {user:?} handling"
        );
    }

    let captured = trace.captured();
    // Exact warn counts per header: two session warnings (raw non-ASCII and
    // whitespace-only) and one user warning (surrounding whitespace). The
    // session count pins the whitespace-only case: if the empty-value filter
    // were `!value.trim().is_empty()`, "   " would be dropped silently with
    // no warn and this count would be 1.
    assert_eq!(
        captured.matches("x-harnx-session").count(),
        2,
        "the session header must warn once per invalid session value: {captured}"
    );
    assert_eq!(
        captured.matches("x-harnx-user").count(),
        1,
        "the user header must warn once for its one invalid value: {captured}"
    );
    assert!(
        !captured.contains("alice") && !captured.contains("café"),
        "the warnings must not contain the values: {captured}"
    );
}

#[derive(Clone, Default)]
struct WarnWriter(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for WarnWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Capture the dispatcher's own warnings without mirroring them to stderr:
/// the warn under test names the header only, so nothing sensitive can land
/// in the output either way.
fn capture_warn_trace() -> WarnWriter {
    let output = WarnWriter::default();
    let writer = output.clone();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .init();
    output
}

impl WarnWriter {
    fn captured(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}
