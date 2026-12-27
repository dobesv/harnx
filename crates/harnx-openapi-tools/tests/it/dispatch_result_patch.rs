//! `--tool-result-patch` on dispatched responses: what a patch may change,
//! what is redacted again, and what an agent sees when a patch or the API
//! fails. Previews and retention are covered in `dispatch_output_policy`.

use std::sync::{Arc, Mutex};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use harnx_openapi_tools::dispatch::{DispatchConfig, Dispatcher};
use harnx_openapi_tools::{Catalog, SpecDocument};
use harnx_toolset::{ToolInvokeError, Toolset as _};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::dispatch_recorder::{MockRecorder, PlannedResponse};

/// Private response data that isn't a credential, so the built-in redaction
/// can't hide a leak.
const SENTINEL: &str = "private-cookie-5d21";
const PATCH_TEXT: &str = "patch-text-marker-83f0";

/// The README's "Result patches" examples. Keep both copies the same.
const README_EVENTS_PATCH: &str = r#"if .name != "listEvents" then .
elif (.body | type) == "array" then
  .headers = {} | .body |= map({timestamp, status, rule})
else error("unexpected body") end"#;
const README_BINARY_PATCH: &str = r#"if .name == "getReport" and .body_encoding == "base64" then
  .body_encoding = "json" | .body = null
else . end"#;

fn catalog() -> Catalog {
    let operation = |id: &str| json!({"operationId": id, "responses": {}});
    let document = json!({"openapi": "3.0.3", "paths": {
        "/events": {"get": operation("listEvents"), "head": operation("headEvents")},
        "/report": {"get": operation("getReport")}
    }});
    Catalog::build(&SpecDocument::from_value(document).unwrap(), "patchapi").unwrap()
}

struct Api {
    mock: MockRecorder,
    dispatcher: Dispatcher,
}

impl Api {
    async fn new(patches: &[&str]) -> Self {
        Self::with_secret(patches, None).await
    }

    /// A server whose `X-Api-Key` value is a configured secret.
    async fn with_secret(patches: &[&str], secret: Option<&str>) -> Self {
        harnx_core::require_nextest();
        let mock = MockRecorder::spawn_http(Arc::new(|_| {
            PlannedResponse::empty("204 No Content", vec![])
        }))
        .await;
        let mut config = DispatchConfig {
            base_url: Some(mock.url("")),
            headers: secret
                .map(|value| format!("X-Api-Key: {value}"))
                .into_iter()
                .collect(),
            result_patches: patches.iter().map(|patch| patch.to_string()).collect(),
            ..Default::default()
        };
        config.allow_destination("127.0.0.1", Some(mock.port));
        let dispatcher = Dispatcher::new(catalog(), config).unwrap();
        Self { mock, dispatcher }
    }

    async fn call(&self, tool: &str, response: PlannedResponse) -> Result<Value, Value> {
        self.mock.enqueue(response);
        self.dispatcher
            .invoke(tool, json!({}), CancellationToken::new())
            .await
            .map_err(|error| match error {
                ToolInvokeError::Recoverable(text) => serde_json::from_str(&text).unwrap(),
                other => panic!("expected a recoverable error, got {other:?}"),
            })
    }
}

fn json_response(status: &str, body: &Value) -> PlannedResponse {
    PlannedResponse::json(status, vec![], body.to_string())
}

fn binary_response(bytes: &[u8]) -> PlannedResponse {
    binary_response_with("200 OK", bytes)
}

fn binary_response_with(status: &str, bytes: &[u8]) -> PlannedResponse {
    PlannedResponse::Http {
        status: status.into(),
        headers: vec![("Content-Type".into(), "application/octet-stream".into())],
        body: bytes.to_vec(),
    }
}

fn events() -> Value {
    json!([
        {"timestamp": 1, "status": "blocked", "rule": "r1", "cookie": SENTINEL},
        {"timestamp": 2, "status": "allowed", "rule": "r2", "cookie": SENTINEL}
    ])
}

#[tokio::test]
async fn readme_projection_keeps_only_the_listed_fields() {
    let api = Api::new(&[README_EVENTS_PATCH]).await;
    let response = PlannedResponse::json(
        "200 OK",
        vec![("X-Request-Id", SENTINEL)],
        events().to_string(),
    );
    assert_eq!(
        api.call("listEvents", response).await.unwrap(),
        json!({"status": 200, "headers": {}, "body_encoding": "json", "body": [
            {"timestamp": 1, "status": "blocked", "rule": "r1"},
            {"timestamp": 2, "status": "allowed", "rule": "r2"}
        ]})
    );

    let unexpected = json_response("200 OK", &json!({"events": events()}));
    let error = api.call("listEvents", unexpected).await.unwrap_err();
    assert_eq!(error["error"]["kind"], "patch_error", "{error}");
    assert_eq!(error["error"]["status"], 200, "{error}");
    assert!(!error.to_string().contains(SENTINEL), "{error}");
    assert!(!error.to_string().contains("unexpected body"), "{error}");
}

#[tokio::test]
async fn readme_binary_patch_replaces_the_bytes_with_null() {
    let api = Api::new(&[README_EVENTS_PATCH, README_BINARY_PATCH]).await;
    assert_eq!(
        api.call("getReport", binary_response(&[0xff, 0, 1]))
            .await
            .unwrap(),
        json!({
            "status": 200,
            "headers": {"content-type": "application/octet-stream"},
            "body_encoding": "json",
            "body": null
        })
    );
}

#[tokio::test]
async fn patches_run_in_order_and_see_the_raw_tool_name() {
    let api = Api::new(&[
        ".body = {steps: [.name], keys: (keys | sort)}",
        ".body.steps += [\"second\"]",
        // Omitting `name` from the output is allowed.
        ".body.steps += [\"third\"] | del(.name)",
    ])
    .await;
    let result = api
        .call("listEvents", json_response("200 OK", &events()))
        .await
        .unwrap();
    assert_eq!(
        result["body"],
        json!({
            "steps": ["listEvents", "second", "third"],
            "keys": ["body", "body_encoding", "headers", "name", "status"]
        })
    );
    assert!(result.get("name").is_none(), "{result}");
}

#[tokio::test]
async fn scoped_patch_leaves_other_operations_alone_but_withholds_their_error_bodies() {
    let patched = Api::new(&[README_EVENTS_PATCH]).await;
    let plain = Api::new(&[]).await;
    let response = || {
        PlannedResponse::json(
            "200 OK",
            vec![("X-Request-Id", "req-7")],
            events().to_string(),
        )
    };
    assert_eq!(
        patched.call("getReport", response()).await,
        plain.call("getReport", response()).await
    );

    for tool in ["getReport", "listEvents"] {
        for (status, code) in [("404 Not Found", 404), ("503 Service Unavailable", 503)] {
            for body in [
                PlannedResponse::json(status, vec![], json!({"why": SENTINEL}).to_string()),
                PlannedResponse::text(status, vec![], SENTINEL),
                PlannedResponse::text(status, vec![], SENTINEL.repeat(200)),
            ] {
                assert_eq!(
                    patched.call(tool, body).await.unwrap_err(),
                    json!({"error": {
                        "kind": "http_error",
                        "message": format!(
                            "upstream returned HTTP {code}: upstream detail omitted because \
                             --tool-result-patch is configured"
                        ),
                        "status": code
                    }})
                );
            }
        }
    }
}

/// An empty error body has no detail to omit, so its message stays plain.
#[tokio::test]
async fn empty_and_binary_error_bodies_are_reported_without_detail() {
    let api = Api::new(&["."]).await;
    let omitted = ": upstream detail omitted because --tool-result-patch is configured";
    let binary = [SENTINEL.as_bytes(), &[0xff]].concat();
    for (status, code) in [("404 Not Found", 404), ("503 Service Unavailable", 503)] {
        for (response, detail) in [
            (PlannedResponse::empty(status, vec![]), ""),
            (binary_response_with(status, &binary), omitted),
        ] {
            assert_eq!(
                api.call("listEvents", response).await.unwrap_err(),
                json!({"error": {
                    "kind": "http_error",
                    "message": format!("upstream returned HTTP {code}{detail}"),
                    "status": code
                }})
            );
        }
    }
}

#[tokio::test]
async fn without_result_patches_http_errors_keep_their_detail() {
    let api = Api::new(&[]).await;
    let binary = PlannedResponse::Http {
        status: "500 Oops".into(),
        headers: vec![("Content-Type".into(), "image/png".into())],
        body: vec![0xff],
    };
    for (response, status, detail) in [
        (
            json_response("404 Not Found", &json!({"why": "gone"})),
            404,
            ": {\"why\":\"gone\"}",
        ),
        (
            PlannedResponse::text("404 Not Found", vec![], "gone"),
            404,
            ": gone",
        ),
        (binary, 500, ": binary upstream body omitted"),
        (PlannedResponse::empty("503 Busy", vec![]), 503, ""),
        (
            PlannedResponse::text("500 Oops", vec![], "x".repeat(1025)),
            500,
            ": upstream detail omitted (above error detail byte limit)",
        ),
    ] {
        assert_eq!(
            api.call("listEvents", response).await.unwrap_err(),
            json!({"error": {
                "kind": "http_error",
                "message": format!("upstream returned HTTP {status}{detail}"),
                "status": status
            }})
        );
    }
}

#[tokio::test]
async fn redirect_responses_are_patched() {
    let api = Api::new(&[README_EVENTS_PATCH]).await;
    let response = PlannedResponse::json(
        "302 Found",
        vec![("Location", "https://files.example.com/private-cookie-5d21")],
        events().to_string(),
    );
    let result = api.call("listEvents", response).await.unwrap();
    assert_eq!(result["status"], 302);
    assert_eq!(result["body"][1]["rule"], "r2");
    assert!(!result.to_string().contains(SENTINEL), "{result}");
}

#[tokio::test]
async fn identity_patch_changes_nothing() {
    let patched = Api::new(&["."]).await;
    let plain = Api::new(&[]).await;
    let numbers = r#"{"f":1.0,"exp":1e16,"tiny":1.5e-9,"max":18446744073709551615,"min":-9223372036854775808,"huge":123456789012345678901234567890,"third":0.1}"#;
    let cases: [(&str, &str, PlannedResponse); 7] = [
        ("listEvents", "json", json_response("200 OK", &events())),
        (
            "listEvents",
            "json",
            PlannedResponse::json("200 OK", vec![], numbers),
        ),
        ("listEvents", "json", json_response("200 OK", &Value::Null)),
        (
            "listEvents",
            "text",
            PlannedResponse::text("200 OK", vec![], "a\u{0}\u{1f600}\n"),
        ),
        ("listEvents", "base64", binary_response(&[0xff, 0xfe, 0, 1])),
        (
            "listEvents",
            "empty",
            PlannedResponse::empty("204 No Content", vec![]),
        ),
        ("headEvents", "empty", json_response("200 OK", &events())),
    ];
    for (tool, encoding, response) in cases {
        let expected = plain.call(tool, response.clone()).await.unwrap();
        assert_eq!(expected["body_encoding"], encoding);
        let actual = patched.call(tool, response).await.unwrap();
        assert_eq!(actual.to_string(), expected.to_string());
    }
}

/// Redaction isn't idempotent when the marker contains the secret: a second
/// pass would turn `[redacted]` into `[[redacted]]`.
#[tokio::test]
async fn unchanged_bodies_are_not_redacted_twice() {
    for patch in [".", ".headers = {}"] {
        let api = Api::with_secret(&[patch], Some("redacted")).await;
        for (response, body) in [
            (
                json_response("200 OK", &json!({"note": "was redacted"})),
                json!({"note": "was [redacted]"}),
            ),
            (
                PlannedResponse::text("200 OK", vec![], "was redacted"),
                json!("was [redacted]"),
            ),
        ] {
            let result = api.call("listEvents", response).await.unwrap();
            assert_eq!(result["body"], body, "patch {patch}");
            let headers = result["headers"].as_object().unwrap();
            assert_eq!(headers.is_empty(), patch != ".", "{headers:?}");
        }
    }
}

#[tokio::test]
async fn a_secret_a_patch_reassembles_is_redacted() {
    let secret = "joined-secret-9f3";
    let split = json!({"a": "joined-", "b": "secret-9f3", "kept": "safe"});
    let api = Api::with_secret(
        &[
            r#"if .name == "listEvents" then .body = {value: (.body.a + .body.b), kept: .body.kept}
             else .body_encoding = "text" | .body = "v=\(.body.a)\(.body.b) \(.body.kept)" end"#,
        ],
        Some(secret),
    )
    .await;
    let result = api
        .call("listEvents", json_response("200 OK", &split))
        .await
        .unwrap();
    assert_eq!(
        result["body"],
        json!({"value": "[redacted]", "kept": "safe"})
    );
    let result = api
        .call("getReport", json_response("200 OK", &split))
        .await
        .unwrap();
    assert_eq!(result["body_encoding"], "text");
    assert_eq!(result["body"], "v=[redacted] safe");
}

/// Redacting the whole envelope would turn this status into a string.
#[tokio::test]
async fn status_stays_numeric_when_it_matches_a_secret() {
    let api = Api::with_secret(&[".body = {code: .status}"], Some("200")).await;
    let result = api
        .call("listEvents", json_response("200 OK", &events()))
        .await
        .unwrap();
    assert_eq!(result["status"], json!(200));
    assert_eq!(result["body"], json!({"code": "[redacted]"}));
}

/// Call `listEvents` through a failing `patch` and check the error carries the
/// original status and a fixed reason, but no response data or patch text.
async fn assert_patch_fails(patch: &str, response: PlannedResponse, status: u16, reason: &str) {
    let patch = format!("\"{PATCH_TEXT}\" as $unused | ({patch})");
    let api = Api::new(&[&patch]).await;
    let error = api.call("listEvents", response).await.unwrap_err();
    assert_eq!(error["error"]["kind"], "patch_error", "{patch}: {error}");
    assert_eq!(error["error"]["status"], status, "{patch}: {error}");
    let message = error["error"]["message"].as_str().unwrap();
    assert!(
        message.starts_with(&format!(
            "upstream call completed with HTTP {status}, but its result was withheld: \
             --tool-result-patch"
        )),
        "{patch}: {message}"
    );
    assert!(message.contains(reason), "{patch}: {message}");
    for private in [SENTINEL, PATCH_TEXT, "blocked", "listEvents"] {
        assert!(!message.contains(private), "{patch}: {message}");
    }
    assert_eq!(api.mock.request_count(), 1, "the call isn't repeated");
}

#[tokio::test]
async fn invalid_patch_output_is_withheld_with_the_original_status() {
    let evaluation = "failed during evaluation";
    let shape = "isn't an object with status, headers, body_encoding and body";
    let headers = "added or changed a response header";
    let body = "changed the body without returning";
    for (patch, reason) in [
        ("error(.body)", evaluation),
        (".body[0].cookie | error", evaluation),
        ("empty", "--tool-result-patch patch 1 of 1"),
        ("., .", "--tool-result-patch patch 1 of 1"),
        (".body", shape),
        ("null", shape),
        (".body[0].cookie", shape),
        ("del(.status)", shape),
        ("del(.headers)", shape),
        ("del(.body_encoding)", shape),
        ("del(.body)", shape),
        (".extra = .body", "unexpected top-level key"),
        (".name = .body[0].cookie", "changed the operation name"),
        (".name = null", "changed the operation name"),
        (".status = 204", "changed the HTTP status"),
        (".status = \"201\"", "changed the HTTP status"),
        (".headers[\"x-extra\"] = .body[0].cookie", headers),
        (".headers[\"content-type\"] = .body[0].cookie", headers),
        (".headers[\"content-type\"] = null", headers),
        (".headers = null", headers),
        (".headers = []", headers),
        (".body_encoding = \"base64\" | .body = \"AAAA\"", body),
        (".body_encoding = \"base64\"", body),
        (".body_encoding = \"empty\" | .body = null", body),
        (".body_encoding = \"text\"", body),
        (".body_encoding = \"yaml\"", body),
        (".body_encoding = null", body),
    ] {
        let response = json_response("201 Created", &events());
        assert_patch_fails(patch, response, 201, reason).await;
    }
}

#[tokio::test]
async fn base64_and_text_bodies_cannot_be_relabelled_or_rewritten_as_base64() {
    let body = "changed the body without returning";
    let bytes = [SENTINEL.as_bytes(), &[0xff]].concat();
    for patch in [
        ".body = \"AAAA\"",
        ".body = null",
        ".body_encoding = \"empty\"",
        ".body_encoding = \"text\" | .body = null",
    ] {
        assert_patch_fails(patch, binary_response(&bytes), 200, body).await;
    }
    let text = || PlannedResponse::text("200 OK", vec![], SENTINEL);
    assert_patch_fails(".body_encoding = \"base64\"", text(), 200, body).await;
    assert_patch_fails(".body = 7", text(), 200, body).await;
    // An empty response can't gain a body while still labelled `empty`.
    let empty = PlannedResponse::empty("204 No Content", vec![]);
    assert_patch_fails(".body = 7", empty, 204, body).await;
}

#[tokio::test]
async fn headers_may_be_dropped_and_binary_kept_as_is() {
    let api = Api::new(&["del(.headers.location)"]).await;
    let mut response = binary_response(&[0xff, 7]);
    if let PlannedResponse::Http { headers, .. } = &mut response {
        headers.push(("Location".into(), format!("https://x.example/{SENTINEL}")));
    }
    assert_eq!(
        api.call("getReport", response).await.unwrap(),
        json!({
            "status": 200,
            "headers": {"content-type": "application/octet-stream"},
            "body_encoding": "base64",
            "body": STANDARD.encode([0xff, 7])
        })
    );
}

/// These fail before there is a decoded body to patch, so a patch must not
/// change their messages.
#[tokio::test]
async fn read_size_and_content_encoding_failures_keep_their_messages() {
    let patched = Api::new(&["error(\"must not run\")"]).await;
    let oversized = json_response("200 OK", &json!("x".repeat(256 * 1024)));
    let encoded = PlannedResponse::json("200 OK", vec![("Content-Encoding", "gzip")], SENTINEL);
    let truncated = PlannedResponse::json("200 OK", vec![("Content-Length", "500")], SENTINEL);
    let many_headers = "z".repeat(17 * 1024);
    let large_headers = PlannedResponse::empty("200 OK", vec![("X-Filler", &many_headers)]);
    for (response, kind, message) in [
        (
            oversized,
            "limit_exceeded",
            "HTTP response body exceeds the inline download budget",
        ),
        (
            encoded,
            "transport_error",
            "upstream used an unsupported HTTP content encoding",
        ),
        (truncated, "transport_error", "API HTTP exchange failed"),
        (
            large_headers,
            "limit_exceeded",
            "HTTP headers exceed the inline header budget",
        ),
    ] {
        assert_eq!(
            patched.call("listEvents", response).await.unwrap_err(),
            json!({"error": {"kind": kind, "message": message, "status": 200}})
        );
    }
}

/// Every message this crate logs, in order. nextest runs each test in its own
/// process, so installing a logger affects no other test.
static LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct CaptureLogger;

impl log::Log for CaptureLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.target().starts_with("harnx_openapi_tools")
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            LOGGED.lock().unwrap().push(record.args().to_string());
        }
    }

    fn flush(&self) {}
}

/// Record this crate's log messages for the rest of the process.
pub(crate) fn capture_logs() {
    harnx_core::require_nextest();
    log::set_logger(&CaptureLogger).unwrap();
    log::set_max_level(log::LevelFilter::Trace);
}

pub(crate) fn take_logged() -> Vec<String> {
    std::mem::take(&mut *LOGGED.lock().unwrap())
}

/// A JSON response may nest as deep as `serde_json` parses, which is over the
/// patch limit once the envelope is added.
#[tokio::test]
async fn a_response_too_deep_to_patch_is_withheld() {
    let nested = |depth: usize| format!("{}1{}", "[".repeat(depth), "]".repeat(depth));
    let api = Api::new(&["."]).await;
    let response = PlannedResponse::json("200 OK", vec![], nested(126));
    let result = api.call("listEvents", response).await.unwrap();
    assert_eq!(result["body"].to_string(), nested(126));

    let response = PlannedResponse::json("200 OK", vec![], nested(127));
    assert_eq!(
        api.call("listEvents", response).await.unwrap_err(),
        json!({"error": {
            "kind": "patch_error",
            "message": "upstream call completed with HTTP 200, but its result was withheld: \
                        --tool-result-patch patch 1 of 1 input exceeds the per-stage document \
                        depth limit (128)",
            "status": 200
        }})
    );
}

/// HTTP errors quote the upstream body, so only patch failures may be logged.
/// Those give the configured limit, but not the size or depth that broke it.
#[tokio::test]
async fn only_patch_failures_are_logged_and_without_measured_sizes() {
    capture_logs();

    let plain = Api::new(&[]).await;
    for status in ["404 Not Found", "503 Service Unavailable"] {
        let response = PlannedResponse::text(status, vec![], SENTINEL);
        let error = plain.call("listEvents", response).await.unwrap_err();
        assert!(error.to_string().contains(SENTINEL), "{error}");
    }
    assert_eq!(*LOGGED.lock().unwrap(), Vec::<String>::new());

    for (patch, reason) in [
        // 100 KB doubled seven times is over the 8 MiB limit.
        (
            "reduce range(7) as $i (.; .body += .body)",
            "size limit (8388608 bytes)",
        ),
        (
            "reduce range(200) as $i (.; .body |= [.])",
            "depth limit (128)",
        ),
    ] {
        let api = Api::new(&[".", patch]).await;
        let response =
            PlannedResponse::json("200 OK", vec![], json!("x".repeat(100_000)).to_string());
        let error = api.call("listEvents", response).await.unwrap_err();
        let message = format!(
            "upstream call completed with HTTP 200, but its result was withheld: \
             --tool-result-patch patch 2 of 2 output exceeds the per-stage document {reason}"
        );
        assert_eq!(
            error,
            json!({"error": {"kind": "patch_error", "message": message, "status": 200}})
        );
        assert_eq!(
            std::mem::take(&mut *LOGGED.lock().unwrap()),
            [format!("API server 'patchapi': {message}")]
        );
    }
}
