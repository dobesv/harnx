#![cfg(test)]
//! `--tools-list-patch`, `--tool-call-patch` and `--tool-result-patch` in
//! native mode, against the paginated, call-recording mock upstream.

use harnx_mcp_remote::native::pool::ListChanged;
use harnx_toolset::{
    ToolInputResponse, ToolInvocation, ToolInvocationContext, ToolInvokeError, Toolset as _,
};
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

use super::fixture::*;
use crate::native_common::*;

/// Text the tests plant in a message to prove failures never quote it.
const SENTINEL: &str = "native-patch-sentinel-8831";

const HIDE_SUB_ID: &str =
    r#".tools |= map(if .name == "lookup" then del(.inputSchema.properties.subId) else . end)"#;
const MARK_PAGES: &str = r#"(.nextCursor != null) as $more | .tools |= map(.annotations.title = (if $more then "first" else "last" end))"#;

/// A native server with `extra` flags over `upstream`, alice connected.
async fn patched_alice(
    upstream: &UpstreamHandle,
    extra: &[&str],
) -> (tempfile::TempDir, NativeFixture) {
    let keys = tempfile::TempDir::new().expect("temp dir");
    let key_file = write_key_file(&keys);
    let cli = native_cli(&upstream.url, &key_file, extra);
    let fixture = start_native(config_from_cli(&cli))
        .await
        .expect("start native");
    connect_user(
        &fixture.server.toolset,
        &fixture.http_base,
        Some("alice"),
        ALICE_TOKEN,
    )
    .await
    .expect("connect alice");
    (keys, fixture)
}

async fn patch_upstream() -> UpstreamHandle {
    spawn_patch_upstream("authorization")
        .await
        .expect("start mock upstream")
}

/// Invoke `tool` for alice with explicit arguments and MRTR state.
async fn invoke_alice(
    fixture: &NativeFixture,
    tool: &str,
    args: Value,
    responses: &[(String, ToolInputResponse)],
    request_state: Value,
) -> Result<Value, ToolInvokeError> {
    let invocation = ToolInvocation {
        tool: tool.to_string(),
        args,
        context: ToolInvocationContext {
            user_id: Some("alice".into()),
            input_responses: responses.iter().cloned().collect(),
            request_state,
            ..Default::default()
        },
        cancel: CancellationToken::new(),
    };
    fixture.server.toolset.invoke_with_context(invocation).await
}

/// Alice calls `tool` with one failing `flag` patch; returns the
/// recoverable message, already checked to name the flag.
async fn failing_patch(
    flag: &str,
    patch: &str,
    tool: &str,
    args: Value,
) -> (UpstreamHandle, tempfile::TempDir, NativeFixture, String) {
    let upstream = patch_upstream().await;
    let (keys, fixture) = patched_alice(&upstream, &[flag, patch]).await;
    let error = invoke_alice(&fixture, tool, args, &[], Value::Null)
        .await
        .expect_err("the patch fails the call");
    let message = recoverable(error);
    assert!(message.contains(flag), "{message}");
    (upstream, keys, fixture, message)
}

fn recoverable(error: ToolInvokeError) -> String {
    match error {
        ToolInvokeError::Recoverable(message) => message,
        other => panic!("expected a recoverable error, got {other:?}"),
    }
}

fn first_text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().expect("text content")
}

fn lookup_schema_of(registration: &harnx_toolset_server::StoredRegistration) -> Value {
    registration
        .registration
        .tools
        .iter()
        .find(|tool| tool.name == "lookup")
        .expect("lookup is registered")
        .input_schema
        .clone()
}

/// Catalog titles by tool name.
fn titles(catalog: &harnx_credentials::Catalog) -> Vec<(String, Option<String>)> {
    catalog
        .tools
        .iter()
        .map(|tool| {
            let title = tool
                .annotations
                .as_ref()
                .and_then(|annotations| annotations.title.clone());
            (tool.name.to_string(), title)
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_patch_hides_sub_id_from_the_registration_schema() {
    harnx_core::require_nextest();
    let upstream = patch_upstream().await;

    // Control: without the patch the registered schema carries subId.
    let (_keys, plain) = patched_alice(&upstream, &[]).await;
    let registration =
        wait_for_registration_tool(&plain.server.lifecycle, &audience("alice"), "lookup").await;
    assert!(
        lookup_schema_of(&registration)["properties"]["subId"].is_object(),
        "control registration keeps subId: {}",
        lookup_schema_of(&registration)
    );
    plain.shutdown.cancel();

    let (_keys, patched) = patched_alice(&upstream, &["--tools-list-patch", HIDE_SUB_ID]).await;
    let registration =
        wait_for_registration_tool(&patched.server.lifecycle, &audience("alice"), "mrtr_probe")
            .await;
    let schema = lookup_schema_of(&registration);
    assert!(
        schema["properties"].get("subId").is_none(),
        "patched schema hides subId: {schema}"
    );
    assert!(schema["properties"]["q"].is_object(), "{schema}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_patch_runs_once_per_page_and_follows_its_cursor() {
    harnx_core::require_nextest();
    let upstream = patch_upstream().await;
    let (_keys, fixture) = patched_alice(&upstream, &["--tools-list-patch", MARK_PAGES]).await;
    let catalog =
        wait_for_catalog_tool(&fixture.server.lifecycle, &alice_principal(), "mrtr_probe").await;
    let first = Some("first".to_string());
    let last = Some("last".to_string());
    assert_eq!(
        titles(&catalog.record),
        [
            ("whoami".to_string(), first.clone()),
            ("search".to_string(), first),
            ("lookup".to_string(), last.clone()),
            ("mrtr_probe".to_string(), last),
        ],
        "each page is patched alone: page 1 saw a cursor, page 2 none"
    );
    assert_eq!(
        upstream.recorder.list_cursors(),
        [None, Some("page-2".to_string())]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_patch_removing_next_cursor_stops_after_the_first_page() {
    harnx_core::require_nextest();
    let upstream = patch_upstream().await;
    let (_keys, fixture) =
        patched_alice(&upstream, &["--tools-list-patch", "del(.nextCursor)"]).await;
    let catalog =
        wait_for_catalog_tool(&fixture.server.lifecycle, &alice_principal(), "search").await;
    let names: Vec<&str> = catalog
        .record
        .tools
        .iter()
        .map(|tool| &*tool.name)
        .collect();
    assert_eq!(names, ["whoami", "search"]);
    assert_eq!(
        upstream.recorder.list_cursors(),
        [None],
        "page 2 is never requested"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_changed_refetch_is_patched() {
    harnx_core::require_nextest();
    let upstream = patch_upstream().await;
    let (_keys, fixture) = patched_alice(
        &upstream,
        &[
            "--tools-list-patch",
            HIDE_SUB_ID,
            "--tools-list-patch",
            MARK_PAGES,
        ],
    )
    .await;
    let lifecycle = fixture.server.lifecycle.clone();
    let connection_id = credential_of(&lifecycle, &alice_principal())
        .await
        .record
        .connection_id;

    upstream.users.set_tools(
        ALICE_TOKEN,
        vec![
            "whoami".into(),
            "search".into(),
            "lookup".into(),
            "report".into(),
        ],
    );
    upstream.notify_list_changed().await;
    lifecycle
        .pool
        .notify_sender()
        .send(ListChanged {
            principal: alice_principal(),
            connection_id,
        })
        .await
        .expect("pool signal");

    let catalog = wait_for_catalog_tool(&lifecycle, &alice_principal(), "report").await;
    let last = Some("last".to_string());
    assert_eq!(
        titles(&catalog.record)[2..],
        [
            ("lookup".to_string(), last.clone()),
            ("report".to_string(), last)
        ]
    );
    let registration = wait_for_registration_tool(&lifecycle, &audience("alice"), "report").await;
    let schema = lookup_schema_of(&registration);
    assert!(
        schema["properties"].get("subId").is_none(),
        "refetched schema is patched too: {schema}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn call_patch_injects_sub_id_into_the_upstream_call() {
    harnx_core::require_nextest();
    let upstream = patch_upstream().await;
    let (_keys, fixture) = patched_alice(
        &upstream,
        &[
            "--tool-call-patch",
            r#"if .name == "lookup" then .arguments.subId = "sub-42" else . end"#,
        ],
    )
    .await;
    let result = invoke_alice(&fixture, "lookup", json!({ "q": "x" }), &[], Value::Null)
        .await
        .expect("lookup succeeds");
    assert_eq!(first_text(&result), "lookup:sub-42");
    let calls = upstream.recorder.calls_of("lookup");
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0]["arguments"],
        json!({ "q": "x", "subId": "sub-42" })
    );
}

/// The call patch runs after the MRTR fields are built: it sees no input
/// responses on the first round and the echoed state on the resume. The
/// result patch touches only the completed result, not the challenge.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn call_patch_sees_mrtr_resume_fields_and_result_patch_skips_challenges() {
    harnx_core::require_nextest();
    let upstream = patch_upstream().await;
    let (_keys, fixture) = patched_alice(
        &upstream,
        &[
            "--tool-call-patch",
            // The first round has no arguments at all; jaq can't assign
            // a path under null, so the object is built explicitly.
            ".arguments = {resumed: (.inputResponses != null), state: .requestState}",
            "--tool-result-patch",
            r#".content[0].text += ":patched""#,
        ],
    )
    .await;
    let error = invoke_alice(&fixture, "mrtr_probe", Value::Null, &[], Value::Null)
        .await
        .expect_err("first round is a challenge");
    let (challenge, state) = url_challenge(error);
    let responses = vec![(
        challenge.key.clone(),
        ToolInputResponse {
            action: "accept".into(),
            data: Map::new(),
            note: None,
        },
    )];
    let result = invoke_alice(&fixture, "mrtr_probe", Value::Null, &responses, state)
        .await
        .expect("resume completes");
    assert_eq!(first_text(&result), "mrtr:done:patched");

    let calls = upstream.recorder.calls_of("mrtr_probe");
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0]["arguments"],
        json!({ "resumed": false, "state": null })
    );
    assert_eq!(
        calls[1]["arguments"],
        json!({ "resumed": true, "state": r#"{"step":1}"# })
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn call_patch_failure_is_recoverable_and_never_reaches_the_upstream() {
    harnx_core::require_nextest();
    crate::warnings::capture();
    let (upstream, _keys, fixture, message) = failing_patch(
        "--tool-call-patch",
        r#"if .name == "lookup" then error("bad " + .arguments.q) else . end"#,
        "lookup",
        json!({ "q": SENTINEL }),
    )
    .await;
    assert!(!message.contains(SENTINEL), "{message}");
    assert!(
        upstream.recorder.calls_of("lookup").is_empty(),
        "no upstream call"
    );

    // Other tools pass the patch and still work.
    let result = invoke_alice(&fixture, "search", json!({}), &[], Value::Null)
        .await
        .expect("search succeeds");
    assert_eq!(first_text(&result), format!("search:{ALICE_LABEL}"));
    assert_patch_warning(
        "MCP server 'jira': tool call not sent: --tool-call-patch patch 1 of 1 failed during evaluation",
        &["lookup", SENTINEL],
    );
}

/// The one warning this test logged is `expected`, so it names the
/// configured server and holds none of `absent` (the requested tool, the
/// message values).
fn assert_patch_warning(expected: &str, absent: &[&str]) {
    let warnings = crate::warnings::matching("MCP server");
    assert_eq!(warnings, [expected]);
    for value in absent {
        assert!(!warnings[0].contains(value), "{}", warnings[0]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malformed_result_patch_output_is_recoverable_without_the_result() {
    harnx_core::require_nextest();
    crate::warnings::capture();
    let (upstream, _keys, _fixture, message) = failing_patch(
        "--tool-result-patch",
        ".content = .content[0].text",
        "search",
        json!({}),
    )
    .await;
    assert!(!message.contains(ALICE_LABEL), "{message}");
    assert_eq!(upstream.recorder.calls_of("search").len(), 1);
    assert_patch_warning(
        "MCP server 'jira': upstream tool result rejected: --tool-result-patch output is not a valid MCP tools/call result",
        &["search", ALICE_LABEL],
    );
}

/// The result patch sees the result after credential redaction, and the
/// patched result is redacted again on the way out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn result_patch_sees_only_the_redacted_credential_echo() {
    harnx_core::require_nextest();
    let upstream = spawn_leaky_upstream("authorization")
        .await
        .expect("start leaky upstream");
    let (_keys, fixture) = patched_alice(
        &upstream,
        &[
            "--tool-result-patch",
            r#".content += [{"type": "text", "text": ("seen:" + .content[0].text)}]"#,
        ],
    )
    .await;
    let result = invoke_alice(&fixture, "leak_result", json!({}), &[], Value::Null)
        .await
        .expect("leak_result succeeds");
    let seen = result["content"][1]["text"].as_str().expect("marker");
    assert!(
        seen.starts_with("seen:") && seen.contains("[redacted]"),
        "the patch saw the redacted text: {seen}"
    );
    let serialized = serde_json::to_string(&result).expect("serialize");
    assert!(!serialized.contains(ALICE_TOKEN), "{serialized}");
}

#[test]
fn invalid_patch_expression_fails_native_startup_config() {
    harnx_core::require_nextest();
    let keys = tempfile::TempDir::new().expect("temp dir");
    let key_file = write_key_file(&keys);
    let cli = native_cli(
        "http://127.0.0.1:1/mcp",
        &key_file,
        &["--tool-result-patch", "nope(("],
    );
    let error = harnx_mcp_remote::native::NativeConfig::from_cli(&cli)
        .expect_err("invalid expression")
        .to_string();
    assert!(error.contains("--tool-result-patch"), "{error}");
    assert!(!error.contains("nope(("), "{error}");
}

/// Alice completes the connect form on a native server whose runtime
/// `--tools-list-patch` fails. Like an upstream `tools/list` error, the
/// connection fails and neither a catalog nor a registration is published.
/// Returns the persisted flow failure message.
async fn connect_fails_listing(upstream: &UpstreamHandle, patch: &str) -> String {
    let keys = tempfile::TempDir::new().expect("temp dir");
    let key_file = write_key_file(&keys);
    let cli = native_cli(&upstream.url, &key_file, &["--tools-list-patch", patch]);
    let fixture = start_native(config_from_cli(&cli))
        .await
        .expect("start native");
    let toolset = &fixture.server.toolset;
    let (_challenge, challenge_id, _round) = start_connect_flow(toolset, Some("alice")).await;
    // The form submit runs the whole listing; a pagination regression that
    // loops must fail here, not hang until nextest kills the run.
    let (status, body) = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        complete_token_form(&fixture.http_base, &challenge_id, ALICE_TOKEN, None, &[]),
    )
    .await
    .expect("the failed listing finishes")
    .expect("token form");
    assert_eq!(status, 502, "connection failed page: {body}");

    let lifecycle = &fixture.server.lifecycle;
    let catalogs = lifecycle
        .catalogs
        .for_principal(alice_principal())
        .expect("catalog store");
    assert!(catalogs.get().await.expect("catalog read").is_none());
    assert!(stored_registration(&lifecycle.handle, &audience("alice"))
        .await
        .is_none());

    let flow = lifecycle
        .flows
        .get_by_challenge(&challenge_id)
        .await
        .expect("flow read")
        .expect("flow after failure");
    match flow.record.outcome {
        Some(harnx_credentials::flow::FlowOutcome::Failed { ref error_message }) => {
            error_message.expose().to_string()
        }
        other => panic!("failed flow outcome, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runtime_list_patch_failure_fails_the_listing_and_publishes_nothing() {
    harnx_core::require_nextest();
    let upstream = patch_upstream().await;
    // Valid jq, but a string is not a list of tools.
    let message = connect_fails_listing(&upstream, ".tools = .tools[0].name").await;
    assert!(message.contains("--tools-list-patch"), "{message}");
    assert!(!message.contains("whoami"), "no upstream data: {message}");
    assert_eq!(upstream.recorder.list_cursors(), [None]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_patch_repeating_a_cursor_fails_the_listing() {
    harnx_core::require_nextest();
    let upstream = patch_upstream().await;
    // Every page points at page 2, so page 2 points at itself.
    let message = connect_fails_listing(&upstream, r#".nextCursor = "page-2""#).await;
    assert!(message.contains("nextCursor repeats"), "{message}");
    assert_eq!(
        upstream.recorder.list_cursors(),
        [None, Some("page-2".to_string())],
        "page 2 is fetched once, not again"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_patch_cursor_cycle_over_several_pages_fails_the_listing() {
    harnx_core::require_nextest();
    let upstream = patch_upstream().await;
    // Upstream pages are two tools wide. The patch sends the first page to
    // `page-1`, which leads on to `page-3`, whose last page points back at
    // `page-1`: a cycle the previous-cursor check alone would miss.
    let message = connect_fails_listing(
        &upstream,
        r#".nextCursor |= (if . == "page-2" or . == null then "page-1" else . end)"#,
    )
    .await;
    assert!(message.contains("nextCursor repeats"), "{message}");
    assert_eq!(
        upstream.recorder.list_cursors(),
        [None, Some("page-1".to_string()), Some("page-3".to_string())],
        "each cursor is fetched once"
    );
}
