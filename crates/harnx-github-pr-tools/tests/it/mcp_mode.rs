// SPDX-License-Identifier: MIT OR Apache-2.0

//! The built binary in MCP mode has no harnx session to act for, so every tool call
//! comes back as a recoverable tool error rather than a protocol failure.

use serde_json::{json, Value};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

#[tokio::test]
async fn mcp_stdio_tool_calls_are_refused_as_unattested() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_harnx-github-pr-tools"))
        .arg("--mcp-stdio")
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut replies = BufReader::new(child.stdout.take().unwrap()).lines();
    let messages = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "github-pr-test", "version": "1"},
        }}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
            "name": "watch_pull_request",
            "arguments": {"pr_url": "https://github.com/o/r/pull/7"},
        }}),
    ];
    let mut call: Option<Value> = None;
    for message in messages {
        stdin
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
        if message.get("id").is_none() {
            continue;
        }
        let line = tokio::time::timeout(Duration::from_secs(15), replies.next_line())
            .await
            .expect("an MCP reply in time")
            .unwrap()
            .expect("an MCP reply");
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert!(reply.get("error").is_none(), "{reply}");
        call = Some(reply);
    }
    let result = &call.unwrap()["result"];
    assert_eq!(result["isError"], true, "{result}");
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    assert!(text.contains("session_unattested"), "{result}");
    drop(stdin);
    let status = tokio::time::timeout(Duration::from_secs(15), child.wait())
        .await
        .expect("exit after stdin closes")
        .unwrap();
    assert!(status.success(), "{status}");
}
