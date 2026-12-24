#![cfg(unix)]

use crate::hook_process::HookProcess;
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

fn unique_temp_dir(name: &str) -> PathBuf {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before unix epoch")
        .as_millis();
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("harnx-github-app-hook-{name}-{millis}-{id}"));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn resident_github_app_hook_injects_api_and_git_headers_and_passthrough() {
    let temp_dir = unique_temp_dir("override");
    let counter_path = temp_dir.join("counter.txt");
    let counter_string = counter_path.display().to_string();
    let expires_at = "2999-01-01T00:00:00Z";
    let envs = [
        (
            "GITHUB_APP_INSTALLATION_TOKEN",
            "ghs_test_installation_token",
        ),
        ("GITHUB_APP_INSTALLATION_TOKEN_EXPIRES_AT", expires_at),
        ("GITHUB_APP_TEST_COUNTER_FILE", counter_string.as_str()),
    ];
    let mut process = match HookProcess::spawn("github-app-auth-hook.py", &envs) {
        Some(process) => process,
        None => return,
    };

    let api = process.request(json!({
        "id": "evt-1",
        "method": "GET",
        "host": "api.github.com",
        "path": "/repos/octo/demo/issues",
        "headers": {}
    }));
    assert_eq!(api["id"], "evt-1");
    assert_eq!(
        api["headers"]["authorization"],
        "Bearer ghs_test_installation_token"
    );

    let git = process.request(json!({
        "id": "evt-2",
        "method": "GET",
        "host": "github.com",
        "path": "/octo/demo.git/info/refs",
        "headers": {}
    }));
    assert_eq!(git["id"], "evt-2");
    assert_eq!(
        git["headers"]["authorization"],
        "Basic eC1hY2Nlc3MtdG9rZW46Z2hzX3Rlc3RfaW5zdGFsbGF0aW9uX3Rva2Vu"
    );

    let passthrough = process.request(json!({
        "id": "evt-3",
        "method": "GET",
        "host": "example.com",
        "path": "/hello",
        "headers": {"x-demo": "1"}
    }));
    assert_eq!(passthrough, json!({"id": "evt-3"}));

    let count = std::fs::read_to_string(counter_path).expect("read counter file");
    assert_eq!(count.trim(), "1");
}

#[test]
fn resident_github_app_hook_caches_installation_token_across_requests() {
    let temp_dir = unique_temp_dir("cache");
    let counter_path = temp_dir.join("counter.txt");
    let counter_string = counter_path.display().to_string();
    let expires_at = "2999-01-01T00:00:00Z";
    let envs = [
        (
            "GITHUB_APP_INSTALLATION_TOKEN",
            "ghs_cached_installation_token",
        ),
        ("GITHUB_APP_INSTALLATION_TOKEN_EXPIRES_AT", expires_at),
        ("GITHUB_APP_TEST_COUNTER_FILE", counter_string.as_str()),
    ];
    let mut process = match HookProcess::spawn("github-app-auth-hook.py", &envs) {
        Some(process) => process,
        None => return,
    };

    for id in ["evt-11", "evt-12", "evt-13"] {
        let response = process.request(json!({
            "id": id,
            "method": "GET",
            "host": "uploads.github.com",
            "path": "/repos/octo/demo/releases/assets/1",
            "headers": {}
        }));
        assert_eq!(
            response["headers"]["authorization"],
            "Bearer ghs_cached_installation_token"
        );
    }

    let count = std::fs::read_to_string(counter_path).expect("read counter file");
    assert_eq!(count.trim(), "1");
}
