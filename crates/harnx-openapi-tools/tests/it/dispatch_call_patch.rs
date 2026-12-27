//! `--tool-call-patch` on tool arguments: what reaches the wire, which later
//! checks still apply, and that a failed patch sends nothing.

use std::sync::Arc;

use harnx_openapi_tools::dispatch::{DispatchConfig, Dispatcher};
use harnx_openapi_tools::{build_catalog_with_controls, Catalog, SpecDocument};
use harnx_toolset::{ToolInvokeError, Toolset as _};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::dispatch_auth::{
    oauth_config, sequential_token_responder, write_secret_file, CLIENT_SECRET,
};
use crate::dispatch_recorder::{MockRecorder, PlannedResponse, RecordedRequest};
use crate::dispatch_result_patch::{capture_logs, take_logged};

/// Private argument data. No configured secret matches it, so redaction can't
/// hide a leak.
const SENTINEL: &str = "private-host-71c4";
const PATCH_TEXT: &str = "patch-text-marker-2e6b";

/// The README's worked "Call patches" pair. Keep both copies the same.
pub(crate) const README_SPEC_PATCH: &str = r#".paths["/detections"].get |= (
  .summary = "List detections for one host. Send hostname, from and to (RFC 3339 times) in query. Leave filter out: the server builds it."
  | .parameters = [.parameters[]? | select(.name != "filter")]
      + [("hostname", "from", "to", "filter") | {name: ., in: "query", schema: {type: "string"}}]
)"#;
pub(crate) const README_CALL_PATCH: &str = r#"if .name != "listDetections" then .
elif (.arguments.query | [.hostname, .from, .to] | all(type == "string")) then
  .arguments.query |= (.filter = ({hostname, from, to} | tojson) | del(.hostname, .from, .to))
else error("hostname, from and to are required") end"#;

/// The API the README's pair is for: `filter` is a JSON document in a query
/// field, which the spec declares with `content`.
pub(crate) fn detections_document() -> Value {
    json!({"openapi": "3.0.3", "paths": {"/detections": {"get": {
        "operationId": "listDetections",
        "summary": "List detections",
        "parameters": [
            {"name": "limit", "in": "query", "schema": {"type": "integer"}},
            {"name": "filter", "in": "query", "required": true, "content": {
                "application/json": {"schema": {"type": "object"}}
            }}
        ],
        "responses": {}
    }}}})
}

fn friendly_query() -> Value {
    json!({
        "hostname": "db-1 & co",
        "from": "2026-01-01T00:00:00Z",
        "to": "2026-01-02T00:00:00Z"
    })
}

fn items_catalog() -> Catalog {
    let string = json!({"type": "string"});
    let document = json!({
        "openapi": "3.0.3",
        "components": {"securitySchemes": {
            "key": {"type": "apiKey", "in": "query", "name": "api_key"}
        }},
        "paths": {
            "/items/{id}": {"get": {
                "operationId": "getItem",
                "parameters": [
                    {"name": "id", "in": "path", "required": true, "schema": string},
                    {"name": "q", "in": "query", "schema": string},
                    {"name": "extra", "in": "query", "style": "form", "explode": true,
                     "schema": {"type": "object", "additionalProperties": string}},
                    {"name": "X-Trace", "in": "header", "schema": string}
                ],
                "responses": {}
            }},
            "/items": {"post": {
                "operationId": "addItem",
                "requestBody": {"content": {"application/json": {"schema": {}}}},
                "responses": {}
            }}
        }
    });
    Catalog::build(&SpecDocument::from_value(document).unwrap(), "callapi").unwrap()
}

/// An API that records requests, with OAuth so token requests count too.
struct Api {
    token: MockRecorder,
    mock: MockRecorder,
    dispatcher: Dispatcher,
    _secret: tempfile::TempDir,
}

impl Api {
    async fn new(patches: &[&str]) -> Self {
        Self::with_catalog(items_catalog(), patches).await
    }

    async fn with_catalog(catalog: Catalog, patches: &[&str]) -> Self {
        harnx_core::require_nextest();
        let token = MockRecorder::spawn_http(sequential_token_responder("tok-", Some(3600))).await;
        let mock = MockRecorder::spawn_http(Arc::new(|_| {
            PlannedResponse::empty("204 No Content", vec![])
        }))
        .await;
        let (secret, path) = write_secret_file(CLIENT_SECRET);
        let config = DispatchConfig {
            headers: vec!["X-Fixed: operator".into()],
            allow_headers: vec!["X-Extra".into()],
            call_patches: patches.iter().map(|patch| patch.to_string()).collect(),
            ..oauth_config(&token, &mock, path)
        };
        let dispatcher = Dispatcher::new(catalog, config).unwrap();
        Self {
            token,
            mock,
            dispatcher,
            _secret: secret,
        }
    }

    async fn detections() -> Self {
        let document = SpecDocument::from_value(detections_document()).unwrap();
        let catalog = build_catalog_with_controls(
            &document,
            "detections",
            &[README_SPEC_PATCH.to_string()],
            Default::default(),
            &[],
        )
        .unwrap();
        Self::with_catalog(catalog, &[README_CALL_PATCH]).await
    }

    /// Call `tool`, check `prepare_request` agreed about the target, and
    /// return the one request the API received.
    async fn sent(&self, tool: &str, args: Value) -> RecordedRequest {
        let before = self.mock.request_count();
        let prepared = self.dispatcher.prepare_request(tool, &args).unwrap();
        self.dispatcher
            .invoke(tool, args, CancellationToken::new())
            .await
            .unwrap();
        let requests = self.mock.requests();
        assert_eq!(requests.len(), before + 1);
        let request = requests.into_iter().next_back().unwrap();
        let url = prepared.url();
        let query = url.query().map(|q| format!("?{q}")).unwrap_or_default();
        assert_eq!(request.target, format!("{}{query}", url.path()));
        request
    }

    /// Call `tool`, expecting the same error from `prepare_request`, and no
    /// connection to the API or the token endpoint.
    async fn refused(&self, tool: &str, args: Value) -> Value {
        let prepared = self.dispatcher.prepare_request(tool, &args).unwrap_err();
        let invoked = self
            .dispatcher
            .invoke(tool, args, CancellationToken::new())
            .await
            .unwrap_err();
        let error = payload(invoked);
        assert_eq!(payload(prepared), error);
        assert_eq!(self.mock.accept_count(), 0, "API contacted: {error}");
        assert_eq!(self.token.accept_count(), 0, "IdP contacted: {error}");
        error["error"].clone()
    }
}

fn payload(error: ToolInvokeError) -> Value {
    let ToolInvokeError::Recoverable(text) = error else {
        panic!("expected a recoverable error, got {error:?}")
    };
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn readme_call_patch_builds_the_json_filter() {
    let api = Api::detections().await;
    let mut query = friendly_query();
    query["limit"] = json!(5);
    let request = api.sent("listDetections", json!({"query": query})).await;
    let url = url::Url::parse(&api.mock.url(&request.target)).unwrap();
    let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
    let filters: Vec<_> = pairs.iter().filter(|(name, _)| name == "filter").collect();
    assert_eq!(filters.len(), 1, "{pairs:?}");
    assert_eq!(
        serde_json::from_str::<Value>(&filters[0].1).unwrap(),
        friendly_query()
    );
    assert!(pairs.contains(&("limit".into(), "5".into())), "{pairs:?}");
    assert_eq!(pairs.len(), 2, "{pairs:?}");
    assert_eq!(api.token.request_count(), 1, "the token recorder works");
}

#[tokio::test]
async fn readme_call_patch_refuses_missing_and_mistyped_fields() {
    let api = Api::detections().await;
    let mut cases = vec![json!({}), json!({"query": {"filter": "{}"}})];
    for field in ["hostname", "from", "to"] {
        let mut query = friendly_query();
        query.as_object_mut().unwrap().remove(field);
        cases.push(json!({"query": query.clone()}));
        query[field] = json!(7);
        cases.push(json!({"query": query}));
    }
    for args in cases {
        let error = api.refused("listDetections", args).await;
        assert_eq!(
            error,
            json!({
                "kind": "patch_error",
                "message": "no API request was sent: --tool-call-patch patch 1 of 1 \
                            failed during evaluation"
            })
        );
    }
}

/// `query.item` isn't in the schema, so this also shows raw arguments aren't
/// validated against it.
#[tokio::test]
async fn call_patches_run_in_order_and_can_be_scoped_to_one_operation() {
    let api = Api::new(&[
        r#"if .name == "getItem" then .arguments.path = {id: .arguments.query.item} | del(.arguments.query.item) else . end"#,
        r#"if .name == "getItem" then .arguments.query.q = "\(.arguments.path.id)-second" else . end"#,
        r#"if .name == "getItem" then .arguments.query.q += "-third" else . end"#,
    ])
    .await;
    let request = api.sent("getItem", json!({"query": {"item": "a"}})).await;
    assert_eq!(request.target, "/api/items/a?q=a-second-third");

    let body = json!({"query": {"item": "a"}, "max": 18446744073709551615u64, "f": 1.0});
    let plain = Api::new(&[]).await;
    let args = json!({"body": body});
    let patched = api.sent("addItem", args.clone()).await;
    let expected = plain.sent("addItem", args).await;
    assert_eq!(patched.target, "/api/items");
    assert_eq!(patched.body, expected.body);
    assert_eq!(patched.body, body.to_string().into_bytes());
}

/// Every way a patch or its output can be refused, with the exact error, so
/// none can carry arguments or patch text or claim the call completed.
#[tokio::test]
async fn refused_call_patches_send_no_api_or_token_request() {
    let stage = |what: &str| format!("--tool-call-patch patch 1 of 1 {what}");
    let shape = "--tool-call-patch returned a value that isn't an object with only name and \
                 arguments"
        .to_string();
    let name = "--tool-call-patch changed the operation name".to_string();
    for (patch, reason) in [
        (
            "empty",
            stage("produced no output; expected exactly one value"),
        ),
        (
            "., .",
            stage("produced multiple outputs; expected exactly one value"),
        ),
        ("error(.arguments)", stage("failed during evaluation")),
        (
            ".arguments.path.id | error",
            stage("failed during evaluation"),
        ),
        (".arguments", shape.clone()),
        ("null", shape.clone()),
        ("[.name, .arguments]", shape.clone()),
        ("del(.name)", shape.clone()),
        ("del(.arguments)", shape.clone()),
        (".extra = .arguments", shape),
        (".name = \"addItem\"", name.clone()),
        (".name = .arguments.path.id", name.clone()),
        (".name = null", name),
        (
            ".arguments.query.q = \"x\" * 9000000",
            stage("output exceeds the per-stage document size limit (8388608 bytes)"),
        ),
        (
            "reduce range(200) as $i (.; .arguments |= [.])",
            stage("output exceeds the per-stage document depth limit (128)"),
        ),
    ] {
        let error = refused_by(patch).await;
        let message = format!("no API request was sent: {reason}");
        assert_eq!(
            error,
            json!({"kind": "patch_error", "message": message}),
            "{patch}"
        );
    }
}

/// Patched arguments go through the checks an agent's own arguments do, with
/// the messages those checks already had.
#[tokio::test]
async fn patched_arguments_face_every_later_check() {
    let schema = "tool arguments do not match this operation's input schema";
    let traversal = "path traversal components are not allowed";
    let credential = "model input cannot supply a protected query credential";
    let budget = "encoded tool arguments exceed the inline request budget";
    let nesting = "tool argument nesting exceeds the inline limit";
    for (patch, kind, message) in [
        (".arguments.path.id = 7", "invalid_input", schema),
        ("del(.arguments.path)", "invalid_input", schema),
        (".arguments = []", "invalid_input", schema),
        (".arguments.undeclared = {}", "invalid_input", schema),
        (
            ".arguments.query.q = \"x\" * 400000",
            "limit_exceeded",
            budget,
        ),
        (
            "reduce range(70) as $i (.; .arguments.query |= [.])",
            "limit_exceeded",
            nesting,
        ),
        (".arguments.path.id = \"..\"", "invalid_input", traversal),
        (
            ".arguments.query.extra = {api_key: \"stolen\"}",
            "invalid_input",
            credential,
        ),
    ] {
        assert_eq!(
            refused_by(patch).await,
            json!({"kind": kind, "message": message}),
            "{patch}"
        );
    }
}

#[tokio::test]
async fn patches_cannot_set_forbidden_or_operator_headers() {
    for header in [
        "X-Fixed",
        "x-fixed",
        "Authorization",
        "Host",
        "Cookie",
        "Content-Length",
        "X-Undeclared",
    ] {
        let error = refused_by(&format!(".arguments.headers[\"{header}\"] = \"v\"")).await;
        let message =
            "header is protected, fixed by the operator, or not allowed for this operation";
        assert_eq!(
            error,
            json!({"kind": "invalid_input", "message": message}),
            "{header}"
        );
    }

    let api = Api::new(&[r#".arguments.headers = {"X-Trace": "t-1", "x-extra": "e-1"}"#]).await;
    let request = api.sent("getItem", json!({"path": {"id": "a"}})).await;
    assert_eq!(request.header("x-trace"), Some("t-1"));
    assert_eq!(request.header("x-extra"), Some("e-1"));
    assert_eq!(request.header("x-fixed"), Some("operator"));
}

/// Refuse a `getItem` call that is valid until `patch` runs. It has empty
/// groups because jaq can't assign into a missing one.
async fn refused_by(patch: &str) -> Value {
    let patch = format!("\"{PATCH_TEXT}\" as $unused | ({patch})");
    let args = json!({"path": {"id": SENTINEL}, "query": {}, "headers": {}});
    Api::new(&[&patch]).await.refused("getItem", args).await
}

/// The size, depth and base URL checks run first: a patch can't rescue
/// arguments that were too large to begin with.
#[tokio::test]
async fn raw_arguments_are_bounded_before_patches_run() {
    let api = Api::new(&[r#".arguments = {path: {id: "small"}}"#]).await;
    let deep = (0..70).fold(json!(1), |value, _| json!([value]));
    for (args, message) in [
        (
            json!({"path": {"id": "x".repeat(400_000)}}),
            "encoded tool arguments exceed the inline request budget",
        ),
        (deep, "tool argument nesting exceeds the inline limit"),
    ] {
        assert_eq!(
            api.refused("getItem", args).await,
            json!({"kind": "limit_exceeded", "message": message})
        );
    }
    let request = api.sent("getItem", json!({"anything": SENTINEL})).await;
    assert_eq!(request.target, "/api/items/small");

    let config = DispatchConfig {
        call_patches: vec!["error".into()],
        ..Default::default()
    };
    let offline = Dispatcher::new(items_catalog(), config).unwrap();
    let error = offline.prepare_request("getItem", &json!({})).unwrap_err();
    assert_eq!(payload(error)["error"]["kind"], "transport_error");
}

#[tokio::test]
async fn without_call_patches_requests_and_errors_are_unchanged() {
    let plain = Api::new(&[]).await;
    let schema = "tool arguments do not match this operation's input schema";
    for (args, message) in [
        (json!({}), schema),
        (json!({"path": {"id": 7}}), schema),
        (json!({"path": {"id": "a"}, "query": {"item": "b"}}), schema),
        (
            json!({"path": {"id": ".."}}),
            "path traversal components are not allowed",
        ),
        (
            json!({"path": {"id": "a"}, "query": {"extra": {"api_key": "k"}}}),
            "model input cannot supply a protected query credential",
        ),
    ] {
        assert_eq!(
            plain.refused("getItem", args).await,
            json!({"kind": "invalid_input", "message": message})
        );
    }

    let identity = Api::new(&["."]).await;
    let args = json!({
        "path": {"id": "a/b c"},
        "query": {"q": "\u{e9}&=", "extra": {"k": "v"}},
        "headers": {"X-Trace": "t"}
    });
    let expected = plain.sent("getItem", args.clone()).await;
    assert_eq!(expected.target, "/api/items/a%2Fb%20c?q=%C3%A9%26%3D&k=v");
    let actual = identity.sent("getItem", args).await;
    assert_eq!(actual.target, expected.target);
    assert_eq!(actual.header("x-trace"), expected.header("x-trace"));
}

/// Only the patch's own failures are logged, once per call, naming the server.
#[tokio::test]
async fn call_patch_failures_warn_with_the_server_name_only() {
    capture_logs();
    let patch = format!("error(\"{PATCH_TEXT} \\(.arguments)\")");
    let api = Api::new(&[&patch]).await;
    api.refused("getItem", json!({"path": {"id": SENTINEL}}))
        .await;
    let warning = "API server 'callapi': no API request was sent: --tool-call-patch patch 1 of 1 \
                   failed during evaluation";
    // One from `prepare_request`, one from the call.
    assert_eq!(take_logged(), [warning, warning]);

    // A patch whose output fails a later check: limits, then the schema.
    let error = refused_by(".arguments.query.q = \"x\" * 400000").await;
    assert_eq!(error["kind"], "limit_exceeded", "{error}");
    let error = refused_by(".arguments.path.id = 7").await;
    assert_eq!(error["kind"], "invalid_input", "{error}");
    Api::new(&[]).await.refused("getItem", json!({})).await;
    assert_eq!(take_logged(), Vec::<String>::new());
}
