// SPDX-License-Identifier: MIT OR Apache-2.0

//! The binary lists its tools offline, with no environment at all.

use std::process::Command;

#[test]
fn list_tools_needs_no_environment() {
    let output = Command::new(env!("CARGO_BIN_EXE_harnx-github-pr-tools"))
        .args(["--list-tools", "--format", "json"])
        .env_clear()
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let listed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let text = listed.to_string();
    let mut names: Vec<&str> = [
        "watch_pull_request",
        "unwatch_pull_request",
        "list_pull_request_watches",
    ]
    .into_iter()
    .filter(|name| text.contains(&format!("\"{name}\"")))
    .collect();
    names.sort_unstable();
    assert_eq!(names.len(), 3, "{text}");
    let tools = listed
        .as_array()
        .or_else(|| listed["tools"].as_array())
        .unwrap_or_else(|| panic!("a tool list: {text}"));
    assert_eq!(tools.len(), 3, "{text}");
}
