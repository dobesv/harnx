// SPDX-License-Identifier: MIT OR Apache-2.0
#![cfg(unix)]

use std::path::Path;
use std::process::Command;

fn python_suite(name: &str) {
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/pantheon/scripts")
        .join(name);
    let output = Command::new("python3")
        .arg(script)
        .arg("-v")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env(
            "HARNX_REVIEW_BASH_TOOLS_BIN",
            env!("CARGO_BIN_EXE_harnx-bash-tools"),
        )
        .output()
        .expect("Python review client suite");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    eprintln!("{stdout}\n{stderr}");
    assert!(output.status.success(), "review client suite failed");
}

#[test]
fn review_client_http_tls_waiter_contracts() {
    python_suite("test_harnx_review_client.py");
}

#[test]
fn review_client_actual_cli_template_and_cloud_routes() {
    python_suite("test_review_tool_routes.py");
}
