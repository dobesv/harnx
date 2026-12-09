//! `--tools-list-patch`, `--tool-call-patch` and `--tool-result-patch` in
//! stdio proxy mode, against the paginated, call-recording HTTP upstream
//! (one tool per `tools/list` page).

use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Result;
use rmcp::model::{CallToolRequestParams, PaginatedRequestParams, ProtocolVersion};
use rmcp::service::ClientLifecycleMode;
use serde_json::{json, Value};

use crate::common::{
    proxy_binary_path, spawn_http_test_server, spawn_proxy_client, spawn_proxy_client_env,
    spawn_proxy_client_with_lifecycle, stderr_wait_eof, text_content, tool_args,
};

const SENTINEL: &str = "proxy-patch-sentinel-4417";
/// A requested tool name that no warning may repeat.
const TOOL_SENTINEL: &str = "proxy-tool-name-sentinel-6203";

const HIDE_SUB_ID: &str =
    r#".tools |= map(if .name == "lookup" then del(.inputSchema.properties.subId) else . end)"#;
const MARK_PAGES: &str = r#"(.nextCursor != null) as $more | .tools |= map(.annotations.title = (if $more then "first" else "last" end))"#;

fn page(cursor: Option<&str>) -> Option<PaginatedRequestParams> {
    cursor.map(|cursor| {
        let mut params = PaginatedRequestParams::default();
        params.cursor = Some(cursor.to_string());
        params
    })
}

fn title(tool: &rmcp::model::Tool) -> Option<&str> {
    tool.annotations
        .as_ref()
        .and_then(|annotations| annotations.title.as_deref())
}

/// Each page is patched alone and its cursor reaches the client, which
/// drives pagination. The proxy still connects lazily under the discover
/// flow with patch flags set.
#[tokio::test(flavor = "multi_thread")]
async fn proxy_list_patch_runs_per_page_and_passes_the_cursor_through() -> Result<()> {
    let server = spawn_http_test_server(None, false).await?;
    let url = server.url();
    let lifecycle = ClientLifecycleMode::Auto {
        preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        legacy_version: Some(ProtocolVersion::V_2025_11_25),
    };
    let (proxy, _methods) = spawn_proxy_client_with_lifecycle(
        &[
            "--mcp-stdio",
            "--url",
            &url,
            "--tools-list-patch",
            MARK_PAGES,
            "--tools-list-patch",
            HIDE_SUB_ID,
        ],
        lifecycle,
    )
    .await?;
    assert_eq!(
        server.initialize_count.load(Ordering::SeqCst),
        0,
        "patch flags don't change lazy connect"
    );
    let peer = proxy.peer().clone();

    let first = peer.list_tools(None).await?;
    assert_eq!(first.tools.len(), 1);
    assert_eq!(first.tools[0].name, "echo");
    assert_eq!(title(&first.tools[0]), Some("first"));
    let cursor = first.next_cursor.clone().expect("page 1 has a cursor");

    let second = peer.list_tools(page(Some(&cursor))).await?;
    assert_eq!(second.tools.len(), 1);
    assert_eq!(second.tools[0].name, "lookup");
    assert_eq!(title(&second.tools[0]), Some("last"));
    assert!(second.next_cursor.is_none());
    let schema = Value::Object((*second.tools[0].input_schema).clone());
    assert!(
        schema["properties"].get("subId").is_none(),
        "schema patched: {schema}"
    );
    assert!(schema["properties"]["q"].is_object(), "{schema}");

    assert_eq!(server.recorder.list_cursors(), [None, Some(cursor)]);
    assert_eq!(server.initialize_count.load(Ordering::SeqCst), 1);

    proxy.cancel().await?;
    server.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn proxy_call_patch_injects_arguments_and_result_patch_rewrites_the_result() -> Result<()> {
    let server = spawn_http_test_server(None, false).await?;
    let url = server.url();
    let proxy = spawn_proxy_client(&[
        "--mcp-stdio",
        "--url",
        &url,
        "--tool-call-patch",
        r#"if .name == "lookup" then .arguments.subId = "sub-42" else . end"#,
        "--tool-result-patch",
        r#".content[0].text += ":patched""#,
    ])
    .await?;
    let result = proxy
        .peer()
        .call_tool(
            CallToolRequestParams::new("lookup").with_arguments(tool_args(json!({ "q": "x" }))),
        )
        .await?;
    assert_ne!(result.is_error, Some(true));
    assert_eq!(text_content(&result), "lookup:sub-42:patched");
    let calls = server.recorder.calls_of("lookup");
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0]["arguments"],
        json!({ "q": "x", "subId": "sub-42" })
    );

    proxy.cancel().await?;
    server.shutdown().await;
    Ok(())
}

/// Patch failures never quote the message: call and result failures are
/// tool errors (the failed call never reaches the upstream), a list failure
/// is an MCP error for that request. Each failure is also logged on stderr
/// with the same sanitized text, without message values or the requested
/// tool name.
#[tokio::test(flavor = "multi_thread")]
async fn proxy_patch_failures_are_sanitized() -> Result<()> {
    let server = spawn_http_test_server(None, false).await?;
    let list_error = format!(r#"error("{SENTINEL}" + .tools[0].name)"#);
    let args: Vec<String> = [
        "--mcp-stdio",
        "--url",
        &server.url(),
        "--tools-list-patch",
        &list_error,
        "--tool-call-patch",
        r#"if .name == "echo" then . else error(.arguments.q) end"#,
        "--tool-result-patch",
        ".content = .content[0].text",
    ]
    .iter()
    .map(|arg| arg.to_string())
    .collect();
    let (proxy, _methods, stderr) = spawn_proxy_client_env(&args, &[]).await?;
    let peer = proxy.peer().clone();

    for tool in ["lookup", TOOL_SENTINEL] {
        let call = peer
            .call_tool(
                CallToolRequestParams::new(tool)
                    .with_arguments(tool_args(json!({ "q": SENTINEL }))),
            )
            .await?;
        assert_eq!(call.is_error, Some(true));
        let text = text_content(&call);
        assert!(text.contains("--tool-call-patch"), "{text}");
        assert!(!text.contains(SENTINEL), "{text}");
        assert!(
            server.recorder.calls_of(tool).is_empty(),
            "no upstream call"
        );
    }

    let result = peer
        .call_tool(
            CallToolRequestParams::new("echo")
                .with_arguments(tool_args(json!({ "text": SENTINEL }))),
        )
        .await?;
    assert_eq!(result.is_error, Some(true));
    let text = text_content(&result);
    assert!(text.contains("--tool-result-patch"), "{text}");
    assert!(!text.contains(SENTINEL), "{text}");
    assert_eq!(server.recorder.calls_of("echo").len(), 1);

    let error = peer
        .list_tools(None)
        .await
        .expect_err("list patch fails")
        .to_string();
    assert!(error.contains("--tools-list-patch"), "{error}");
    assert!(!error.contains(SENTINEL), "{error}");

    proxy.cancel().await?;
    assert!(
        stderr_wait_eof(&stderr, Duration::from_secs(10)).await,
        "proxy stderr must close after shutdown"
    );
    let logged = stderr.text();
    for expected in [
        "remote MCP proxy: tool call not sent: --tool-call-patch patch 1 of 1 failed during evaluation",
        "remote MCP proxy: upstream tool result rejected: --tool-result-patch output is not a valid MCP tools/call result",
        "remote MCP proxy: tools/list page rejected: --tools-list-patch patch 1 of 1 failed during evaluation",
    ] {
        assert!(logged.contains(expected), "missing {expected:?} in {logged}");
    }
    assert_eq!(
        logged.matches("tool call not sent").count(),
        2,
        "one warning per rejected call: {logged}"
    );
    assert!(!logged.contains(SENTINEL), "{logged}");
    assert!(!logged.contains(TOOL_SENTINEL), "{logged}");
    server.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn proxy_invalid_patch_expression_exits_before_connecting() -> Result<()> {
    let server = spawn_http_test_server(None, false).await?;
    let bin = proxy_binary_path().expect("harnx-mcp-remote binary");
    let output = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(bin)
            .args([
                "--mcp-stdio",
                "--url",
                &server.url(),
                "--tool-call-patch",
                "nope((",
            ])
            .stdin(std::process::Stdio::null())
            .output(),
    )
    .await??;
    assert!(!output.status.success(), "invalid expression must fail");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--tool-call-patch"), "{stderr}");
    assert!(!stderr.contains("nope(("), "{stderr}");
    assert_eq!(server.initialize_count.load(Ordering::SeqCst), 0);
    assert!(server.recorder.list_cursors().is_empty());
    server.shutdown().await;
    Ok(())
}

/// `--mcp-stdio` applies the output policy after the result patch, with no
/// storage: an oversized result comes back bounded and marked "original not
/// retained", and an upstream `isError` survives bounding.
#[tokio::test(flavor = "multi_thread")]
async fn proxy_bounds_oversized_results_after_the_result_patch() -> Result<()> {
    let server = spawn_http_test_server(None, false).await?;
    let url = server.url();
    let args = [
        "--mcp-stdio",
        "--url",
        &url,
        "--max-result-bytes",
        "1024",
        "--tool-call-patch",
        ".arguments.subId = .arguments.q",
        // Grow the result past the limit, and mark it failed when asked.
        "--tool-result-patch",
        r#"(.content[0].text | endswith("fail")) as $fail | .content[0].text = ("x" * 3000) | if $fail then .isError = true else . end"#,
    ]
    .map(str::to_owned);
    // The command line wins over the environment.
    let (proxy, _methods, stderr) =
        spawn_proxy_client_env(&args, &[("HARNX_MCP_MAX_RESULT_BYTES", "65536")]).await?;
    for (q, failed) in [("ok", false), ("fail", true)] {
        let result = proxy
            .peer()
            .call_tool(
                CallToolRequestParams::new("lookup").with_arguments(tool_args(json!({ "q": q }))),
            )
            .await?;
        let value = serde_json::to_value(&result)?;
        assert!(serde_json::to_vec(&value)?.len() <= 1024, "{value}");
        assert_eq!(result.is_error == Some(true), failed, "{value}");
        let text = text_content(&result);
        assert!(
            text.contains("exceeded the 1024-byte result limit"),
            "{text}"
        );
        assert!(text.contains("original not retained"), "{text}");
        assert!(!text.contains("cid:"), "{text}");
    }

    assert!(
        stderr
            .text()
            .contains("tool result output policy: max_bytes=1024"),
        "{}",
        stderr.text()
    );

    proxy.cancel().await?;
    server.shutdown().await;
    Ok(())
}
