use super::command_selectors;
use crate::operator_tools::OperatorToolRequest;
use harnx_core::middleware::MiddlewareEntry;
use serde_json::{json, Value};

/// Startup claims for one command, with global middleware that needs
/// `helper_token` and the given effective `use_tools`.
fn claims(command: Value, use_tools: &[&str]) -> Vec<String> {
    let config = crate::config::GlobalConfig::default();
    let entry: MiddlewareEntry = serde_json::from_value(json!({
        "name": "helper",
        "match": ".*",
        "bash": "next",
        "tools": ["helper_token"],
    }))
    .unwrap();
    {
        let mut config = config.write();
        config.tool_use = true;
        config.middleware.entries.push(entry);
    }
    let request: OperatorToolRequest = serde_json::from_value(json!({
        "version": 1,
        "session_key": "key",
        "tool_use": true,
        "use_tools": use_tools,
        "json": true,
        "command": command,
    }))
    .unwrap();
    command_selectors(&config, &request).0
}

#[test]
fn call_starts_helper_servers_only_when_some_tool_is_admitted() {
    let call = json!({"action": "call", "name": "fs_read", "args_json": "{}"});
    assert_eq!(
        claims(call.clone(), &["fs_read"]),
        ["fs_read", "helper_token"]
    );
    // Nothing is admitted, so the call is refused before the chain runs.
    assert!(claims(call, &[]).is_empty());
}

#[test]
fn inspection_starts_no_helper_servers() {
    let list = json!({"action": "list", "pattern": null});
    assert_eq!(claims(list, &["fs_read"]), ["fs_read"]);
    let info = json!({"action": "info", "name": "fs_read"});
    assert_eq!(claims(info, &["fs_read"]), ["fs_read"]);
}
