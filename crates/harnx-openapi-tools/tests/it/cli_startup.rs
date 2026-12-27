//! Spawned-binary acceptance for the operator CLI: offline listing, startup
//! validation, effective-name handling, patches and selectors — the behaviors
//! `harnx validate` and operators depend on. Every test runs the real
//! `harnx-openapi-tools` binary and asserts it never needs a broker, an API
//! endpoint or a secret file to list tools.

use std::collections::BTreeSet;
use std::process::ExitStatus;

use serde_json::Value;
use tokio::process::Command;

use crate::common;
use crate::dispatch_call_patch::{detections_document, README_CALL_PATCH, README_SPEC_PATCH};
use harnx_openapi_tools::{build_catalog_with_controls, DEFAULT_SERVER_NAME};

/// Environment a listing must not depend on: broker settings, scope, metrics
/// and healthz listeners, and every secret source. Listing that works only
/// because some of these happen to be unset would be a false pass.
const ENV_TO_REMOVE: &[&str] = &[
    "HARNX_NATS_URL",
    "HARNX_NATS_TOKEN",
    "HARNX_SERVER_SCOPE",
    "HARNX_SERVER_PACKAGE",
    "HARNX_SERVER_CONFIG",
    "HARNX_METRICS_ADDR",
    "HARNX_HEALTHZ_ADDR",
    "HARNX_OPENAPI_BEARER_TOKEN",
];

fn command(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_harnx-openapi-tools"));
    for variable in ENV_TO_REMOVE {
        command.env_remove(variable);
    }
    // Assert ordinary CLI diagnostics even when nextest enables backtraces
    // for the test process. Anyhow otherwise appends one to expected errors.
    command.env("RUST_LIB_BACKTRACE", "0");
    command.args(args);
    command
}

/// Run the binary and return (status, stdout, stderr).
async fn run(args: &[&str]) -> (ExitStatus, String, String) {
    let output = command(args)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .expect("spawn harnx-openapi-tools");
    (
        output.status,
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn json_listing(stdout: &str) -> Value {
    serde_json::from_str(stdout)
        .unwrap_or_else(|error| panic!("listing stdout is not one JSON object ({error}): {stdout}"))
}

fn tool_names(listing: &Value) -> Vec<String> {
    listing["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name").to_string())
        .collect()
}

fn jira_args(extra: &[&str]) -> Vec<String> {
    let mut args = vec![
        "--spec".to_string(),
        common::fixture_path("jira-swagger-v3.json")
            .to_string_lossy()
            .into_owned(),
    ];
    args.extend(extra.iter().map(|a| a.to_string()));
    args
}

fn args_ref(args: &[String]) -> Vec<&str> {
    args.iter().map(String::as_str).collect()
}

/// Run the binary with `--list-tools --format json` plus `extra` and return
/// the parsed listing. Shared by the offline and witness-patch proofs.
async fn list_jira_catalog(extra: &[&str]) -> Value {
    let args = jira_args(&[&["--list-tools", "--format", "json"], extra].concat());
    let (status, stdout, stderr) = run(&args_ref(&args)).await;
    assert!(status.success(), "status {status}; stderr: {stderr}");
    json_listing(&stdout)
}

/// The pinned Jira fixture lists all 630 operations offline: no broker, no API
/// base URL, no secret file that exists. The OAuth trio is complete but the
/// secret file does not exist — if listing read it, this test fails.
#[tokio::test]
async fn offline_listing_covers_the_pinned_jira_catalog() {
    let listing = list_jira_catalog(&[
        "--oauth-token-url",
        "https://id.example.com/token",
        "--oauth-client-id",
        "client",
        "--oauth-client-secret-file",
        "/nonexistent/oauth-secret",
    ])
    .await;
    assert_eq!(listing["server"], DEFAULT_SERVER_NAME);
    let names = tool_names(&listing);
    assert_eq!(names.len(), 630, "pinned fixture must list every operation");
    let unique: BTreeSet<_> = names.iter().collect();
    assert_eq!(unique.len(), names.len(), "tool names must be unique");
}

/// A listing with `--name jira` advertises the same raw names an in-process
/// catalog build assigns for that effective server name.
#[tokio::test]
async fn name_override_budgets_raw_names() {
    let args = jira_args(&["--name", "jira", "--list-tools", "--format", "json"]);
    let (status, stdout, stderr) = run(&args_ref(&args)).await;
    assert!(status.success(), "status {status}; stderr: {stderr}");
    let listing = json_listing(&stdout);
    assert_eq!(listing["server"], "jira");

    let document = common::load_fixture("jira-swagger-v3.json");
    let catalog = build_catalog_with_controls(&document, "jira", &[], Default::default(), &[])
        .expect("in-process catalog");
    let expected: BTreeSet<String> = catalog
        .tool_specs()
        .iter()
        .map(|t| t.name.clone())
        .collect();
    let got: BTreeSet<String> = tool_names(&listing).into_iter().collect();
    assert_eq!(
        got, expected,
        "listing must match the catalog for name 'jira'"
    );
}

/// The three approved witness patches flow through the CLI: the patched mode
/// still lists all 630 operations.
#[tokio::test]
async fn witness_patches_list_the_full_catalog() {
    let listing = list_jira_catalog(&[
        "--spec-patch",
        ".components.schemas.IssueBulkMovePayload.required[0] = \"targetToSourcesMapping\"",
        "--spec-patch",
        ".components.schemas.targetToSourcesMapping.required[4] = \"issueIdsOrKeys\"",
        "--spec-patch",
        ".components.schemas.SecuritySchemeMembersRequest.required[0] = \"members\"",
    ])
    .await;
    assert_eq!(
        tool_names(&listing).len(),
        630,
        "patched mode keeps all operations"
    );
}

/// Default Jira preserves all operations while reporting its three located
/// contradictions across two operations to stderr, not the JSON listing.
#[tokio::test]
async fn default_jira_listing_reports_schema_contradictions() {
    let args = jira_args(&["--list-tools", "--format", "json"]);
    let (status, stdout, stderr) = run(&args_ref(&args)).await;
    assert!(status.success(), "status {status}; stderr: {stderr}");
    assert_eq!(tool_names(&json_listing(&stdout)).len(), 630);
    assert_eq!(stderr.matches("OpenAPI catalog has diagnostics").count(), 1);
    assert!(stderr.contains("schema_diagnostic_count=3"), "{stderr}");
    assert!(stderr.contains("use an explicit --spec-patch"), "{stderr}");
    assert!(
        stderr.contains("POST /rest/api/3/bulk/issues/move"),
        "{stderr}"
    );
    assert!(
        stderr.contains("PUT /rest/api/3/issuesecurityschemes/{schemeId}/level/{levelId}/member"),
        "{stderr}"
    );
}

/// The approved explicit source patches clear all three schema diagnostics
/// without changing the default catalog size.
#[tokio::test]
async fn patched_jira_listing_clears_schema_diagnostics() {
    let args = jira_args(&[
        "--list-tools",
        "--format",
        "json",
        "--spec-patch",
        ".components.schemas.IssueBulkMovePayload.required[0] = \"targetToSourcesMapping\"",
        "--spec-patch",
        ".components.schemas.targetToSourcesMapping.required[4] = \"issueIdsOrKeys\"",
        "--spec-patch",
        ".components.schemas.SecuritySchemeMembersRequest.required[0] = \"members\"",
    ]);
    let (status, stdout, stderr) = run(&args_ref(&args)).await;
    assert!(status.success(), "status {status}; stderr: {stderr}");
    assert_eq!(tool_names(&json_listing(&stdout)).len(), 630);
    assert!(
        !stderr.contains("OpenAPI catalog diagnostics"),
        "patched catalog should emit no diagnostics: {stderr}"
    );
    assert!(
        !stderr.contains("targetToSourcesMapping")
            && !stderr.contains("SecuritySchemeMembersRequest"),
        "patched schema details should not be emitted: {stderr}"
    );
}

/// Unsupported API-key placements include safe scheme/location context, keep
/// operations available and never print unrelated credential values.
#[tokio::test]
async fn unsupported_query_and_cookie_credentials_are_reported_safely() {
    let directory = tempfile::tempdir().expect("temporary spec directory");
    let spec = directory.path().join("credentials.json");
    std::fs::write(
        &spec,
        r#"{
          "openapi": "3.0.1",
          "info": {"title": "credential diagnostic test", "version": "1"},
          "components": {"securitySchemes": {
            "queryKey": {"type": "apiKey", "in": "query", "name": "access_key", "x-secret-value": "credential-value-sentinel"},
            "cookieKey": {"type": "apiKey", "in": "cookie", "name": "session_key"}
          }},
          "paths": {"/safe": {"get": {
            "operationId": "safeOperation",
            "security": [{"queryKey": [], "cookieKey": []}],
            "responses": {"200": {"description": "ok"}}
          }}}
        }"#,
    )
    .expect("write temporary spec");
    let spec = spec.to_string_lossy().into_owned();
    let (status, stdout, stderr) =
        run(&["--spec", &spec, "--list-tools", "--format", "json"]).await;
    assert!(status.success(), "status {status}; stderr: {stderr}");
    assert_eq!(tool_names(&json_listing(&stdout)).len(), 1);
    assert!(stderr.contains("queryKey"), "{stderr}");
    assert!(stderr.contains("access_key"), "{stderr}");
    assert!(stderr.contains("in the query"), "{stderr}");
    assert!(stderr.contains("cookieKey"), "{stderr}");
    assert!(stderr.contains("session_key"), "{stderr}");
    assert!(stderr.contains("in the cookie"), "{stderr}");
    assert!(
        !stdout.contains("credential-value-sentinel")
            && !stderr.contains("credential-value-sentinel"),
        "credential value leaked to CLI output: stdout={stdout:?}, stderr={stderr:?}"
    );

    let (status, stdout, stderr) = run(&[
        "--spec",
        &spec,
        "--list-tools",
        "--format",
        "json",
        "--spec-patch",
        ".components.securitySchemes.queryKey.name = \"patched-secret-sentinel\"",
    ])
    .await;
    assert!(
        status.success(),
        "patched status {status}; stderr: {stderr}"
    );
    assert_eq!(tool_names(&json_listing(&stdout)).len(), 1);
    assert!(
        !stdout.contains("patched-secret-sentinel") && !stderr.contains("patched-secret-sentinel"),
        "patched diagnostic leaked spec content: stdout={stdout:?}, stderr={stderr:?}"
    );
}

/// Unknown `apiKey.in` values are represented by a fixed label, never echoed.
#[tokio::test]
async fn unknown_api_key_location_is_not_echoed() {
    const SENTINEL: &str = "api-key-location-secret-sentinel";
    let directory = tempfile::tempdir().expect("temporary spec directory");
    let spec = directory.path().join("unknown-location.json");
    let document = serde_json::json!({
        "openapi": "3.0.1",
        "info": {"title": "unknown location", "version": "1"},
        "components": {"securitySchemes": {
            "strange": {"type": "apiKey", "in": SENTINEL, "name": "credential"}
        }},
        "paths": {"/safe": {"get": {
            "operationId": "safeOperation",
            "security": [{"strange": []}],
            "responses": {"200": {"description": "ok"}}
        }}}
    });
    std::fs::write(
        &spec,
        serde_json::to_vec(&document).expect("serialize spec"),
    )
    .expect("write temporary spec");
    let spec = spec.to_string_lossy().into_owned();
    let (status, stdout, stderr) =
        run(&["--spec", &spec, "--list-tools", "--format", "json"]).await;

    assert!(status.success(), "status {status}; stderr: {stderr}");
    assert_eq!(tool_names(&json_listing(&stdout)).len(), 1);
    assert!(stderr.contains("an unknown location"), "{stderr}");
    assert!(
        !stdout.contains(SENTINEL) && !stderr.contains(SENTINEL),
        "unknown placement leaked to CLI output: stdout={stdout:?}, stderr={stderr:?}"
    );
}

/// A schema compile failure from patched content must not expose patched tool names.
#[tokio::test]
async fn patched_dispatcher_schema_error_does_not_echo_tool_name() {
    const SENTINEL: &str = "patched-tool-name-secret-sentinel";
    let directory = tempfile::tempdir().expect("temporary spec directory");
    let spec = directory.path().join("patched-schema.json");
    std::fs::write(
        &spec,
        r#"{
          "openapi": "3.0.1",
          "info": {"title": "patched schema", "version": "1"},
          "paths": {"/safe": {"get": {
            "operationId": "safeOperation",
            "parameters": [{"name": "q", "in": "query", "schema": {"type": "string"}}],
            "responses": {"200": {"description": "ok"}}
          }}}
        }"#,
    )
    .expect("write temporary spec");
    let spec = spec.to_string_lossy().into_owned();
    let (status, stdout, stderr) = run(&[
        "--spec",
        &spec,
        "--list-tools",
        "--format",
        "json",
        "--spec-patch",
        &format!(".paths.\"/safe\".get.operationId = \"{SENTINEL}\""),
        "--spec-patch",
        ".paths.\"/safe\".get.parameters[0].schema.type = \"not-a-json-schema-type\"",
    ])
    .await;

    assert!(!status.success(), "invalid dispatcher schema must fail");
    assert!(stdout.is_empty(), "failed listing wrote stdout: {stdout:?}");
    assert!(stderr.contains("spec patch failed"), "{stderr}");
    assert!(stderr.contains("patch 2 of 2"), "{stderr}");
    assert!(!stderr.contains("cannot compile input schema"), "{stderr}");
    assert!(
        !stdout.contains(SENTINEL) && !stderr.contains(SENTINEL),
        "patched tool name leaked: stdout={stdout:?}, stderr={stderr:?}"
    );
    assert!(
        stderr.len() < 2_048,
        "stderr was not bounded: {} bytes",
        stderr.len()
    );
}

/// Repeatable positive selectors keep exactly the union an in-process catalog
/// build selects.
#[tokio::test]
async fn selectors_list_the_expected_subset() {
    let selectors = ["id:getCurrentUser", "route:GET /rest/api/3/search*"];
    let args = jira_args(&[
        "--list-tools",
        "--format",
        "json",
        "--include-operation",
        selectors[0],
        "--include-operation",
        selectors[1],
    ]);
    let (status, stdout, stderr) = run(&args_ref(&args)).await;
    assert!(status.success(), "status {status}; stderr: {stderr}");

    let document = common::load_fixture("jira-swagger-v3.json");
    let catalog = build_catalog_with_controls(
        &document,
        DEFAULT_SERVER_NAME,
        &[],
        Default::default(),
        &selectors.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
    )
    .expect("in-process selection");
    let expected: BTreeSet<String> = catalog
        .tool_specs()
        .iter()
        .map(|t| t.name.clone())
        .collect();
    assert!(!expected.is_empty(), "selection must match something");

    let got: BTreeSet<String> = tool_names(&json_listing(&stdout)).into_iter().collect();
    assert_eq!(got, expected, "CLI selectors must union like the library's");
}

/// A selector matching nothing is a startup error, not an empty listing.
#[tokio::test]
async fn unmatched_selector_fails_startup() {
    let args = jira_args(&["--list-tools", "--include-operation", "id:noSuchOperation*"]);
    let (status, _, stderr) = run(&args_ref(&args)).await;
    assert!(!status.success(), "unmatched selector must fail");
    assert!(stderr.contains("matched no operation"), "{stderr}");
}

/// `--allow-header` extends every operation's published header input — the
/// listing must come from the dispatcher's authoritative `tools()`, not from
/// pre-configuration `Catalog::tool_specs()`. The published property key is
/// the lowercased header name; the dispatcher canonicalizes it back to the
/// wire casing at request time.
#[tokio::test]
async fn allow_header_extends_the_published_schema() {
    let spec = common::fixture_path("oas3.json")
        .to_string_lossy()
        .into_owned();
    let args = [
        "--spec",
        &spec,
        "--list-tools",
        "--format",
        "json",
        "--allow-header",
        "Range",
    ];
    let (status, stdout, stderr) = run(&args).await;
    assert!(status.success(), "status {status}; stderr: {stderr}");
    let listing = json_listing(&stdout);
    for tool in listing["tools"].as_array().expect("tools") {
        let header = &tool["input_schema"]["properties"]["headers"]["properties"]["range"];
        assert!(
            !header.is_null(),
            "tool {} must accept the allowed Range header",
            tool["name"]
        );
    }
}

#[tokio::test]
async fn help_lists_operator_flags() {
    let (status, _, stderr) = run(&["--help"]).await;
    assert!(status.success());
    for expected in [
        "--spec",
        "--spec-url",
        "--spec-tls-cert",
        "--spec-tls-key",
        "--base-url",
        "--spec-patch",
        "--tool-call-patch",
        "--tool-result-patch",
        "--include-operation",
        "--allow-header",
        "--session-id-header",
        "--user-id-header",
        "--oauth-client-secret-file",
        "--tls-cert",
        "--insecure",
        "--allow-destination",
        "--list-tools",
        "--mcp-stdio",
        "--mcp-http",
    ] {
        assert!(stderr.contains(expected), "help must mention {expected}");
    }
}

#[tokio::test]
async fn missing_spec_source_fails() {
    let (status, _, stderr) = run(&["--list-tools"]).await;
    assert!(!status.success());
    assert!(
        stderr.contains("one of --spec <file> or --spec-url"),
        "{stderr}"
    );
}

#[tokio::test]
async fn both_spec_sources_fail() {
    let spec = common::fixture_path("oas3.json")
        .to_string_lossy()
        .into_owned();
    let (status, _, stderr) = run(&[
        "--spec",
        &spec,
        "--spec-url",
        "https://example.com/spec.json",
    ])
    .await;
    assert!(!status.success());
    assert!(stderr.contains("mutually exclusive"), "{stderr}");
}

#[tokio::test]
async fn serving_without_base_url_fails() {
    let spec = common::fixture_path("oas3.json")
        .to_string_lossy()
        .into_owned();
    let (status, _, stderr) = run(&["--spec", &spec, "--mcp-stdio"]).await;
    assert!(!status.success());
    assert!(stderr.contains("--base-url is required"), "{stderr}");
}

#[tokio::test]
async fn parse_errors_do_not_echo_inline_positional_or_invalid_values() {
    let spec = common::fixture_path("oas3.json")
        .to_string_lossy()
        .into_owned();
    let cases = [
        ("--flag-typo=inline-secret-sentinel", "unknown option"),
        (
            "positional-secret-sentinel",
            "unexpected positional argument",
        ),
    ];

    for (argument, diagnostic) in cases {
        let (status, stdout, stderr) = run(&["--spec", &spec, argument]).await;
        assert!(!status.success(), "malformed argv must fail: {argument}");
        assert!(
            stderr.contains(diagnostic),
            "expected {diagnostic}: {stderr}"
        );
        assert!(
            !stdout.contains("secret-sentinel") && !stderr.contains("secret-sentinel"),
            "CLI output leaked an argv value: stdout={stdout:?}, stderr={stderr:?}"
        );
    }

    let secret = "payload-secret-sentinel";
    let (status, stdout, stderr) = run(&["--spec", &spec, "--host-payload-limit", secret]).await;
    assert!(!status.success(), "invalid numeric value must fail");
    assert!(stderr.contains("--host-payload-limit"), "{stderr}");
    assert!(
        !stdout.contains(secret) && !stderr.contains(secret),
        "CLI output leaked invalid value: stdout={stdout:?}, stderr={stderr:?}"
    );
}

/// A server name that cannot leave the required raw-name budget is a startup
/// diagnostic, never a silent truncation.
#[tokio::test]
async fn server_name_without_raw_name_budget_fails() {
    let long_name = "a".repeat(45);
    let spec = common::fixture_path("oas3.json")
        .to_string_lossy()
        .into_owned();
    let (status, _, stderr) = run(&[
        "--spec",
        &spec,
        "--base-url",
        "https://api.example.com",
        "--name",
        &long_name,
    ])
    .await;
    assert!(!status.success());
    assert!(stderr.contains("server name"), "{stderr}");
}

/// A host payload limit too small to serve inline calls is rejected at
/// startup with the dispatcher's own diagnostic.
#[tokio::test]
async fn tiny_host_payload_limit_fails() {
    let spec = common::fixture_path("oas3.json")
        .to_string_lossy()
        .into_owned();
    let (status, _, stderr) = run(&[
        "--spec",
        &spec,
        "--base-url",
        "https://api.example.com",
        "--host-payload-limit",
        "1024",
    ])
    .await;
    assert!(!status.success());
    assert!(stderr.contains("too little room"), "{stderr}");
}

/// Identity-header configuration errors name the flag and the header, and a
/// `--spec-patch` on the same command line does not mask them behind the
/// sanitized patch diagnostic.
#[tokio::test]
async fn identity_header_config_error_is_not_masked_by_spec_patch() {
    const BAD_NAME: &str = "Bad Header Name!";
    let spec = common::fixture_path("oas3.json")
        .to_string_lossy()
        .into_owned();
    let (status, stdout, stderr) = run(&[
        "--spec",
        &spec,
        "--list-tools",
        "--spec-patch",
        ".info.title = \"patched-title\"",
        "--session-id-header",
        BAD_NAME,
    ])
    .await;
    assert!(
        !status.success(),
        "invalid identity header must fail startup"
    );
    assert!(stdout.is_empty(), "failed listing wrote stdout: {stdout:?}");
    assert!(stderr.contains("--session-id-header"), "{stderr}");
    assert!(stderr.contains("valid HTTP header name"), "{stderr}");
    assert!(
        !stderr.contains(BAD_NAME),
        "malformed-name diagnostic leaked the raw flag value: {stderr}"
    );
    assert!(
        !stderr.contains("spec patch failed"),
        "identity config errors must keep their own diagnostic: {stderr}"
    );
}

/// The same-name identity pair is rejected with both flags in the message.
#[tokio::test]
async fn identity_header_same_name_fails_with_both_flags_named() {
    let spec = common::fixture_path("oas3.json")
        .to_string_lossy()
        .into_owned();
    let (status, _, stderr) = run(&[
        "--spec",
        &spec,
        "--list-tools",
        "--session-id-header",
        "X-Id",
        "--user-id-header",
        "x-id",
    ])
    .await;
    assert!(!status.success());
    assert!(stderr.contains("--session-id-header"), "{stderr}");
    assert!(stderr.contains("--user-id-header"), "{stderr}");
    assert!(stderr.contains("x-id"), "{stderr}");
}

/// Client-owned names (`accept`, `accept-encoding`) are rejected through the
/// spawned binary, not only in-process: reqwest fills `accept` when vacant,
/// so an ID-less call would carry a client default under the identity slot.
#[tokio::test]
async fn identity_header_client_owned_name_fails_startup() {
    let spec = common::fixture_path("oas3.json")
        .to_string_lossy()
        .into_owned();
    for client_owned in ["Accept", "accept-encoding"] {
        let (status, stdout, stderr) = run(&[
            "--spec",
            &spec,
            "--list-tools",
            "--user-id-header",
            client_owned,
        ])
        .await;
        assert!(
            !status.success(),
            "client-owned identity header must fail startup"
        );
        assert!(stdout.is_empty(), "failed listing wrote stdout: {stdout:?}");
        assert!(stderr.contains("--user-id-header"), "{stderr}");
        assert!(
            stderr.contains(client_owned.to_ascii_lowercase().as_str()),
            "{stderr}"
        );
        assert!(stderr.contains("HTTP client"), "{stderr}");
    }
}

fn listed_tool<'a>(listing: &'a Value, name: &str) -> &'a Value {
    listing["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .find(|tool| tool["name"] == name)
        .unwrap_or_else(|| panic!("tool {name} is not listed: {listing}"))
}

/// Operation display templates appear in the JSON listing's `meta`; operations
/// without them carry no `meta` at all.
#[tokio::test]
async fn listing_publishes_operation_display_templates() {
    let spec = common::fixture_path("display-templates.json")
        .to_string_lossy()
        .into_owned();
    let (status, stdout, stderr) =
        run(&["--spec", &spec, "--list-tools", "--format", "json"]).await;
    assert!(status.success(), "status {status}; stderr: {stderr}");
    assert!(
        !stderr.contains("template_diagnostic_count"),
        "valid templates must not be reported: {stderr}"
    );
    let listing = json_listing(&stdout);
    let search = listed_tool(&listing, "searchMessages");
    assert_eq!(
        search["meta"]["call_template"],
        "Searched Slack for \"{{ args.query.query }}\""
    );
    assert_eq!(
        search["meta"]["result_template"],
        "{% if result.is_error %}Slack search failed{% else %}{{ result.body.messages.total }} \
         matches (HTTP {{ result.status }}){% endif %}"
    );
    for name in ["postMessage", "getUser"] {
        assert!(
            listed_tool(&listing, name).get("meta").is_none(),
            "{name} declares no templates: {listing}"
        );
    }
}

/// `--spec-patch` can add both extensions to an operation of a spec the
/// operator does not control; other operations stay unchanged.
#[tokio::test]
async fn spec_patch_injects_display_templates() {
    let spec = common::fixture_path("display-templates.json")
        .to_string_lossy()
        .into_owned();
    let (status, stdout, stderr) = run(&[
        "--spec",
        &spec,
        "--list-tools",
        "--format",
        "json",
        "--spec-patch",
        r#".paths["/chat.postMessage"].post["x-harnx-call-template"] = "Posted to {{ args.body.channel }}""#,
        "--spec-patch",
        r#".paths["/chat.postMessage"].post["x-harnx-result-template"] = "HTTP {{ result.status }}""#,
    ])
    .await;
    assert!(status.success(), "status {status}; stderr: {stderr}");
    assert!(
        !stderr.contains("OpenAPI catalog"),
        "valid patched templates must not be reported: {stderr}"
    );
    let listing = json_listing(&stdout);
    assert_eq!(
        listed_tool(&listing, "postMessage")["meta"],
        serde_json::json!({
            "call_template": "Posted to {{ args.body.channel }}",
            "result_template": "HTTP {{ result.status }}"
        })
    );
    assert_eq!(
        listed_tool(&listing, "searchMessages")["meta"]["call_template"],
        "Searched Slack for \"{{ args.query.query }}\""
    );
    assert!(listed_tool(&listing, "getUser").get("meta").is_none());
}

/// Write a one-operation spec whose call template does not compile and
/// whose result template is valid.
fn malformed_template_spec(directory: &tempfile::TempDir, call_template: &str) -> String {
    let spec = directory.path().join("templates.json");
    let document = serde_json::json!({
        "openapi": "3.0.1",
        "info": {"title": "template diagnostics", "version": "1"},
        "paths": {"/search": {"get": {
            "operationId": "templatedSearch",
            "x-harnx-call-template": call_template,
            "x-harnx-result-template": "HTTP {{ result.status }}",
            "responses": {"200": {"description": "ok"}}
        }}}
    });
    std::fs::write(
        &spec,
        serde_json::to_vec(&document).expect("serialize spec"),
    )
    .expect("write temporary spec");
    spec.to_string_lossy().into_owned()
}

/// An unpatched spec with a malformed template keeps the operation, drops
/// only the bad key, and warns with the tool name and key but never the
/// template text.
#[tokio::test]
async fn malformed_template_is_dropped_with_a_named_warning() {
    const SENTINEL: &str = "template-text-sentinel";
    let directory = tempfile::tempdir().expect("temporary spec directory");
    let spec = malformed_template_spec(&directory, &format!("{{{{ {SENTINEL}"));
    let (status, stdout, stderr) =
        run(&["--spec", &spec, "--list-tools", "--format", "json"]).await;
    assert!(status.success(), "status {status}; stderr: {stderr}");
    let listing = json_listing(&stdout);
    assert_eq!(
        listed_tool(&listing, "templatedSearch")["meta"],
        serde_json::json!({"result_template": "HTTP {{ result.status }}"})
    );
    assert_eq!(stderr.matches("OpenAPI catalog has diagnostics").count(), 1);
    assert!(stderr.contains("template_diagnostic_count=1"), "{stderr}");
    assert!(
        stderr.contains(
            "template: API tool templatedSearch (GET /search): dropped x-harnx-call-template \
             because it does not compile"
        ),
        "{stderr}"
    );
    assert!(
        !stderr.contains(SENTINEL),
        "template text leaked to stderr: {stderr}"
    );
}

/// With `--spec-patch`, a malformed template is still dropped, but stderr
/// carries only the count: neither the template text nor the patched
/// operation's identity.
#[tokio::test]
async fn patched_malformed_template_reports_count_only() {
    const TEMPLATE_SENTINEL: &str = "patched-template-sentinel";
    const NAME_SENTINEL: &str = "patchedOperationSentinel";
    let directory = tempfile::tempdir().expect("temporary spec directory");
    let spec = malformed_template_spec(&directory, "Searched {{ args.query.q }}");
    let (status, stdout, stderr) = run(&[
        "--spec",
        &spec,
        "--list-tools",
        "--format",
        "json",
        "--spec-patch",
        &format!(".paths[\"/search\"].get.operationId = \"{NAME_SENTINEL}\""),
        "--spec-patch",
        &format!(
            ".paths[\"/search\"].get[\"x-harnx-call-template\"] = \"{{{{ {TEMPLATE_SENTINEL}\""
        ),
    ])
    .await;
    assert!(status.success(), "status {status}; stderr: {stderr}");
    let listing = json_listing(&stdout);
    assert_eq!(
        listed_tool(&listing, NAME_SENTINEL)["meta"],
        serde_json::json!({"result_template": "HTTP {{ result.status }}"}),
        "the operation stays listed without the bad key"
    );
    assert!(
        stderr.contains("OpenAPI catalog diagnostics withheld"),
        "the dropped template must be reported: {stderr}"
    );
    assert!(stderr.contains("template_diagnostic_count=1"), "{stderr}");
    for leaked in [
        TEMPLATE_SENTINEL,
        NAME_SENTINEL,
        "/search",
        "x-harnx-call-template",
    ] {
        assert!(
            !stderr.contains(leaked),
            "patched diagnostic leaked {leaked}: {stderr}"
        );
    }
}

/// A result patch that doesn't compile stops startup in every mode, under its
/// own flag even next to a valid `--spec-patch`, and without its text.
#[tokio::test]
async fn invalid_result_patch_fails_startup_naming_its_flag() {
    const SENTINEL: &str = "result-patch-text-sentinel";
    let spec = common::fixture_path("oas3.json")
        .to_string_lossy()
        .into_owned();
    let invalid = format!(".body.\"{SENTINEL}\" |");
    let serving = ["--base-url", "https://api.example.com", "--mcp-stdio"];
    let spec_patch = ["--spec-patch", ".info.title = \"patched\""];
    let modes: [&[&str]; 2] = [&["--list-tools"], &serving];
    for mode in modes {
        for extra in [&[][..], &spec_patch] {
            let patches = ["--tool-result-patch", ".", "--tool-result-patch", &invalid];
            let args = [&["--spec", &spec][..], mode, extra, &patches].concat();
            let (status, stdout, stderr) = run(&args).await;
            assert!(!status.success(), "{mode:?} {extra:?}: {stderr}");
            assert!(stdout.is_empty(), "failed startup wrote stdout: {stdout}");
            assert!(
                stderr.contains("--tool-result-patch patch 2 of 2"),
                "{mode:?} {extra:?}: {stderr}"
            );
            assert!(!stderr.contains("spec patch"), "{stderr}");
            assert!(!stderr.contains(SENTINEL), "{stderr}");
        }
    }
}

/// The README's `--spec-patch` tells agents which fields to send, and the
/// schema it publishes accepts a call with only those.
#[tokio::test]
async fn documented_call_patch_pair_lists_the_friendly_fields() {
    let directory = tempfile::tempdir().unwrap();
    let spec = directory.path().join("detections.json");
    std::fs::write(&spec, detections_document().to_string()).unwrap();
    let (status, stdout, stderr) = run(&[
        "--spec",
        spec.to_str().unwrap(),
        "--list-tools",
        "--format",
        "json",
        "--spec-patch",
        README_SPEC_PATCH,
        "--tool-call-patch",
        README_CALL_PATCH,
    ])
    .await;
    assert!(status.success(), "status {status}; stderr: {stderr}");
    let listing = json_listing(&stdout);
    let tool = listed_tool(&listing, "listDetections");
    let description = tool["description"].as_str().unwrap();
    assert!(
        description.contains("Send hostname, from and to"),
        "{description}"
    );
    let schema = jsonschema::validator_for(&tool["input_schema"]).unwrap();
    let query = serde_json::json!({
        "hostname": "db-1",
        "from": "2026-01-01T00:00:00Z",
        "to": "2026-01-02T00:00:00Z"
    });
    assert!(schema.is_valid(&serde_json::json!({ "query": query })));
    assert!(!schema.is_valid(&serde_json::json!({"query": {"host": "db-1"}})));
}

/// A call patch that doesn't compile stops startup under its own flag, alone
/// and next to the documented `--spec-patch`.
#[tokio::test]
async fn invalid_call_patch_fails_startup_naming_its_flag() {
    const SENTINEL: &str = "call-patch-text-sentinel";
    let directory = tempfile::tempdir().unwrap();
    let detections = directory.path().join("detections.json");
    std::fs::write(&detections, detections_document().to_string()).unwrap();
    let plain = common::fixture_path("oas3.json");
    let alone = ["--spec", plain.to_str().unwrap()];
    let documented = [
        "--spec",
        detections.to_str().unwrap(),
        "--spec-patch",
        README_SPEC_PATCH,
    ];
    let invalid = format!(".arguments.\"{SENTINEL}\" |");
    let serving = ["--base-url", "https://api.example.com", "--mcp-stdio"];
    let modes: [&[&str]; 2] = [&["--list-tools"], &serving];
    for mode in modes {
        for source in [&alone[..], &documented] {
            let patches = ["--tool-call-patch", ".", "--tool-call-patch", &invalid];
            let args = [source, mode, &patches].concat();
            let (status, stdout, stderr) = run(&args).await;
            assert!(!status.success(), "{mode:?} {source:?}: {stderr}");
            assert!(stdout.is_empty(), "failed startup wrote stdout: {stdout}");
            assert!(
                stderr.contains("--tool-call-patch patch 2 of 2"),
                "{mode:?} {source:?}: {stderr}"
            );
            assert!(!stderr.contains("spec patch"), "{stderr}");
            assert!(!stderr.contains(SENTINEL), "{stderr}");
        }
    }
}
