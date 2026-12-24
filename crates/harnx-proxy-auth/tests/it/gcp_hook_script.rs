#![cfg(unix)]

use crate::hook_process::HookProcess;
use serde_json::{json, Value};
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
    let dir = std::env::temp_dir().join(format!("harnx-gcp-hook-{name}-{millis}-{id}"));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn resident_gcp_hook_handles_metadata_and_auth_injection() {
    let mut process = match HookProcess::spawn(
        "gcp-auth-hook.py",
        &[("HARNX_GCP_TOKEN_CMD", "printf 'test-token\n'")],
    ) {
        Some(process) => process,
        None => return,
    };

    let metadata = process.request(json!({
        "id": "evt-1",
        "method": "GET",
        "host": "metadata.google.internal",
        "path": "/computeMetadata/v1/instance/service-accounts/default/token",
        "headers": {"metadata-flavor": "google"}
    }));
    assert_eq!(metadata["id"], "evt-1");
    assert_eq!(metadata["respond"]["status"], 200);
    assert_eq!(metadata["respond"]["headers"]["metadata-flavor"], "Google");
    assert_eq!(
        metadata["respond"]["headers"]["content-type"],
        "application/json"
    );
    let metadata_body: Value = serde_json::from_str(
        metadata["respond"]["body"]
            .as_str()
            .expect("metadata body string"),
    )
    .expect("metadata body json");
    assert!(!metadata_body["access_token"]
        .as_str()
        .expect("metadata token string")
        .is_empty());
    assert_eq!(metadata_body["token_type"], "Bearer");
    assert!(
        metadata_body["expires_in"]
            .as_i64()
            .expect("expires_in integer")
            > 0
    );

    let bigquery = process.request(json!({
        "id": "evt-2",
        "method": "GET",
        "host": "bigquery.googleapis.com",
        "path": "/bigquery/v2/projects/demo/jobs",
        "headers": {}
    }));
    assert_eq!(bigquery["id"], "evt-2");
    assert_eq!(bigquery["headers"]["authorization"], "Bearer test-token");
    assert!(bigquery.get("respond").is_none());

    let passthrough = process.request(json!({
        "id": "evt-3",
        "method": "GET",
        "host": "example.com",
        "path": "/hello",
        "headers": {"x-demo": "1"}
    }));
    assert_eq!(passthrough, json!({"id": "evt-3"}));
}

#[test]
fn resident_gcp_hook_mints_once_and_reuses_cached_token() {
    let dir = unique_temp_dir("token-cache");
    let counter_path = dir.join("counter.txt");
    let token_cmd = format!(
        "count_file={} ; count=0; if [ -f \"$count_file\" ]; then count=$(cat \"$count_file\"); fi; count=$((count+1)); printf '%s' \"$count\" > \"$count_file\"; printf 'cached-token\\n'",
        shell_single_quote(&counter_path.display().to_string())
    );

    let mut process =
        match HookProcess::spawn("gcp-auth-hook.py", &[("HARNX_GCP_TOKEN_CMD", &token_cmd)]) {
            Some(process) => process,
            None => return,
        };

    for id in ["evt-11", "evt-12", "evt-13"] {
        let response = process.request(json!({
            "id": id,
            "method": "GET",
            "host": "bigquery.googleapis.com",
            "path": "/bigquery/v2/projects/demo/jobs",
            "headers": {}
        }));
        assert_eq!(response["headers"]["authorization"], "Bearer cached-token");
    }

    let count = std::fs::read_to_string(counter_path).expect("read counter file");
    assert_eq!(count.trim(), "1");
}

fn shell_single_quote(input: &str) -> String {
    format!("'{}'", input.replace('\'', "'\"'\"'"))
}
