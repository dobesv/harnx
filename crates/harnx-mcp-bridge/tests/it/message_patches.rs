//! `--tools-list-patch`, `--tool-call-patch` and `--tool-result-patch` through
//! the bridge binary's diagnostic commands, against `harnx-mock-mcp`.
//! Filter: `message_patches`.

#[cfg(unix)]
#[path = "message_patches/serving.rs"]
mod serving;

use crate::direct_call::Fixture;
use anyhow::Result;
use serde_json::{json, Value};

/// The Pendo recipe's list patch: hide `subId` from every tool that has it.
pub(crate) const PENDO_LIST_PATCH: &str = r#".tools |= map(if .inputSchema.properties.subId then del(.inputSchema.properties.subId) | .inputSchema.required |= ((. // []) - ["subId"]) else . end)"#;

/// A tool whose schema declares `subId` in `properties` and `required`, as
/// Pendo's tools do, beside one that has no `required` list at all.
pub(crate) fn pendo_script(extra: Value) -> Value {
    let mut script = json!({
        "tools": [
            {
                "name": "lookup",
                "description": "Pendo-style tool",
                "input_schema": {
                    "type": "object",
                    "properties": {
                        "subId": {"type": "string"},
                        "query": {"type": "string"}
                    },
                    "required": ["subId", "query"]
                }
            },
            {
                "name": "plain",
                "input_schema": {"type": "object", "properties": {"subId": {"type": "string"}}}
            }
        ],
        "call_result": {"content": [{"type": "text", "text": "upstream text"}]}
    });
    script
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    script
}

fn listed_schemas(stdout: &[u8]) -> Result<Vec<(String, Value)>> {
    let listing: harnx_toolset::listing::ToolListing = serde_json::from_slice(stdout)?;
    Ok(listing
        .tools
        .into_iter()
        .map(|tool| (tool.name, tool.input_schema))
        .collect())
}

fn calls(fixture: &Fixture) -> Result<Vec<Value>> {
    Ok(fixture
        .requests()?
        .into_iter()
        .filter(|event| event["method"] == "tools/call")
        .collect())
}

#[tokio::test]
async fn without_patches_list_tools_shows_sub_id() -> Result<()> {
    let fixture = Fixture::new(pendo_script(json!({})))?;
    let output = fixture.run(&["--list-tools", "--format", "json"]).await?;
    assert!(output.status.success(), "{output:?}");
    let schemas = listed_schemas(&output.stdout)?;
    assert_eq!(schemas[0].0, "lookup");
    assert!(schemas[0].1["properties"].get("subId").is_some());
    assert_eq!(schemas[0].1["required"], json!(["subId", "query"]));
    assert!(schemas[1].1["properties"].get("subId").is_some());
    Ok(())
}

#[tokio::test]
async fn pendo_list_patch_hides_sub_id_from_list_tools() -> Result<()> {
    let fixture = Fixture::new(pendo_script(json!({})))?;
    let output = fixture
        .run(&[
            "--list-tools",
            "--format",
            "json",
            "--tools-list-patch",
            PENDO_LIST_PATCH,
        ])
        .await?;
    assert!(output.status.success(), "{output:?}");
    let schemas = listed_schemas(&output.stdout)?;
    assert_eq!(
        schemas[0].1,
        json!({"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]})
    );
    // The `(. // [])` guard: a schema without `required` gains an empty one.
    assert_eq!(
        schemas[1].1,
        json!({"type": "object", "properties": {}, "required": []})
    );
    Ok(())
}

#[tokio::test]
async fn call_patch_injects_sub_id_into_the_upstream_request() -> Result<()> {
    let fixture = Fixture::new(pendo_script(json!({})))?;
    let output = fixture
        .run(&[
            "--tools-list-patch",
            PENDO_LIST_PATCH,
            "--tool-call-patch",
            r#".arguments.subId = "sub-from-config""#,
            "--call-tool",
            "lookup",
            "--tool-args",
            r#"{"query":"accounts"}"#,
        ])
        .await?;
    assert!(output.status.success(), "{output:?}");
    let calls = calls(&fixture)?;
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0]["params"]["arguments"],
        json!({"query": "accounts", "subId": "sub-from-config"})
    );
    Ok(())
}

#[tokio::test]
async fn result_patch_changes_returned_content() -> Result<()> {
    let fixture = Fixture::new(pendo_script(json!({})))?;
    let output = fixture
        .run(&[
            "--tool-result-patch",
            r#".content[0].text |= ascii_upcase"#,
            "--tool-result-patch",
            r#".structuredContent = {"patched": true}"#,
            "--call-tool",
            "lookup",
        ])
        .await?;
    assert!(output.status.success(), "{output:?}");
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["content"][0]["text"], "UPSTREAM TEXT");
    assert_eq!(result["structuredContent"], json!({"patched": true}));
    Ok(())
}

#[tokio::test]
async fn erroring_call_patch_blocks_the_call_without_echoing_arguments() -> Result<()> {
    let fixture = Fixture::new(pendo_script(json!({})))?;
    let output = fixture
        .run(&[
            "--tool-call-patch",
            "error(.arguments.query)",
            "--call-tool",
            "lookup",
            "--tool-args",
            r#"{"query":"argument-sentinel"}"#,
        ])
        .await?;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "MCP tools/call was not sent: --tool-call-patch patch 1 of 1 failed during evaluation"
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("argument-sentinel"), "{stderr}");
    assert!(calls(&fixture)?.is_empty(), "the upstream was called");
    Ok(())
}

#[tokio::test]
async fn result_patch_output_of_the_wrong_shape_fails_without_original_content() -> Result<()> {
    let fixture = Fixture::new(pendo_script(json!({
        "call_result": {"content": [{"type": "text", "text": "result-sentinel"}]}
    })))?;
    let output = fixture
        .run(&[
            "--tool-result-patch",
            ".content = 5",
            "--call-tool",
            "lookup",
        ])
        .await?;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "MCP tools/call result was discarded: --tool-result-patch output is not a valid MCP tools/call result"
        ),
        "{stderr}"
    );
    assert!(!stderr.contains("result-sentinel"), "{stderr}");
    Ok(())
}

#[tokio::test]
async fn list_patch_output_of_the_wrong_shape_fails_startup() -> Result<()> {
    let fixture = Fixture::new(pendo_script(json!({})))?;
    let output = fixture
        .run(&["--list-tools", "--tools-list-patch", ".tools = \"none\""])
        .await?;
    assert!(!output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--tools-list-patch output is not a valid MCP tools/list result"),
        "{stderr}"
    );
    Ok(())
}

#[tokio::test]
async fn invalid_expression_exits_before_spawning_the_child() -> Result<()> {
    for (flag, mode) in [
        ("--tools-list-patch", &["--list-tools"][..]),
        ("--tool-call-patch", &["--call-tool", "lookup"][..]),
        ("--tool-result-patch", &["--name", "pendo"][..]),
    ] {
        let mut flags = mode.to_vec();
        flags.extend([flag, ".", flag, "expression-sentinel(("]);
        let fixture = Fixture::new(pendo_script(json!({})))?;
        fixture
            .rejected_before_spawn(&flags, &format!("{flag} patch 2 of 2 did not compile"))
            .await?;
        let output = fixture.command(&flags, false).output().await?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("expression-sentinel"), "{stderr}");
    }
    // Disabled builtins are compile errors too.
    Fixture::new(pendo_script(json!({})))?
        .rejected_before_spawn(
            &["--list-tools", "--tool-call-patch", "env"],
            "--tool-call-patch patch 1 of 1 did not compile",
        )
        .await
}

/// A call cancelled before it is dispatched never reaches the server, even
/// with a call patch configured. Cancellation during the patch is covered by
/// `patch_cancel_tests` in the crate, where the patch itself cancels.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_call_with_a_call_patch_is_not_sent() -> Result<()> {
    let fixture = Fixture::new(pendo_script(json!({})))?;
    let patches = harnx_mcp_bridge::MessagePatches::compile(&[], &[".".into()], &[])?;
    let mut bridge =
        harnx_mcp_bridge::BridgeToolset::new_with_patches("pendo", fixture.child_argv(), patches)
            .await?;
    let cancel = tokio_util::sync::CancellationToken::new();
    cancel.cancel();
    let error = harnx_toolset::Toolset::invoke(&bridge, "lookup", json!({"query": "x"}), cancel)
        .await
        .expect_err("the cancelled call fails");
    assert!(
        matches!(&error, harnx_toolset::ToolInvokeError::Recoverable(message) if message == "call cancelled"),
        "{error:?}"
    );
    assert!(calls(&fixture)?.is_empty(), "the upstream was called");
    bridge.shutdown().await
}

/// A requested tool name the patch warnings must not repeat.
const TOOL_SENTINEL: &str = "bridge-tool-name-sentinel-5521";

/// Call and result patch failures are each logged once, with the configured
/// server name and the sanitized error only: not the requested tool name and
/// not message values. The calls go through the library, so nothing else
/// (such as `main`'s error print) can produce these lines.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn patch_failure_warnings_name_the_server_and_not_the_tool() -> Result<()> {
    crate::warnings::capture();
    let fixture = Fixture::new(pendo_script(json!({
        "call_result": {"content": [{"type": "text", "text": "result-sentinel"}]}
    })))?;
    let patches = harnx_mcp_bridge::MessagePatches::compile(
        &[],
        &[r#"if .arguments.block then error(.arguments.query) else .name = "lookup" end"#.into()],
        &[".content = 5".into()],
    )?;
    let mut bridge = harnx_mcp_bridge::BridgeToolset::new_with_patches(
        "warn-probe",
        fixture.child_argv(),
        patches,
    )
    .await?;
    let cancel = tokio_util::sync::CancellationToken::new;
    for args in [
        json!({"query": "argument-sentinel", "block": true}),
        json!({"query": "argument-sentinel"}),
    ] {
        harnx_toolset::Toolset::invoke(&bridge, TOOL_SENTINEL, args, cancel())
            .await
            .expect_err("the patch fails the call");
    }
    assert_eq!(calls(&fixture)?.len(), 1, "only the unblocked call is sent");
    assert_eq!(
        crate::warnings::matching("MCP"),
        [
            "MCP server 'warn-probe': MCP tools/call was not sent: --tool-call-patch patch 1 of 1 failed during evaluation",
            "MCP server 'warn-probe': MCP tools/call result was discarded: --tool-result-patch output is not a valid MCP tools/call result",
        ]
    );
    for warning in crate::warnings::matching("") {
        assert!(!warning.contains(TOOL_SENTINEL), "{warning}");
        assert!(!warning.contains("sentinel"), "{warning}");
    }
    bridge.shutdown().await
}
