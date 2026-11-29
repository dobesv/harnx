//! Offline `harnx validate` coverage for the shipped
//! `example_config/jira-openapi` package: installed as a package, with only
//! the operator-provisioned paths rewritten to test values, it must check
//! cleanly with its tool server listed — proving the offline listing loads
//! only the spec file and contacts no API, IdP or OAuth secret file.

use std::fs;
use std::path::{Path, PathBuf};

use harnx_runtime::config_check::{check_config_dir, CheckOptions, Code, Severity};

use super::shipped::copy_dir;
use super::EnvVarGuard;
use crate::bash_script_mode::workspace_binary;

const PACKAGE: &str = "jira-openapi";

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crates/<crate> sits two levels below the workspace root")
        .to_path_buf()
}

fn jira_fixture() -> PathBuf {
    workspace_root().join("crates/harnx-openapi-tools/tests/fixtures/jira-swagger-v3.json")
}

/// Copy `source` into `target`, which must not exist yet.
/// Rewrite only operator-provisioned values, and only to test-proof ones:
/// the spec becomes the pinned repo fixture; the API base URL and the OAuth
/// token URL become closed loopback ports, so any listing-time API/IdP
/// contact would fail the listing loudly; the OAuth client-secret-file path
/// is left pointing at a file that does not exist, so a listing-time secret
/// read would fail the listing too. Loopback destinations need explicit
/// permission, so `--allow-destination` is appended the way an operator
/// running against a private API would add it.
fn rewrite_server_config(path: &Path) {
    let text = fs::read_to_string(path).unwrap();
    let fixture = jira_fixture();
    let rewritten = text
        .replace(
            "/etc/harnx/specs/jira-swagger-v3.json",
            &fixture.to_string_lossy(),
        )
        .replace(
            "https://api.atlassian.com/ex/jira/<cloud-id>",
            "http://127.0.0.1:9",
        )
        .replace(
            "https://auth.atlassian.com/oauth/token",
            "http://127.0.0.1:9",
        );
    assert_ne!(rewritten, text, "shipped server values changed");
    assert!(rewritten.contains("http://127.0.0.1:9"));
    assert!(fixture.is_file(), "pinned Jira fixture must exist");
    let with_destination = format!("{rewritten}  - --allow-destination\n  - 127.0.0.1\n");
    fs::write(path, with_destination).unwrap();
}

#[tokio::test]
async fn shipped_jira_openapi_package_validates_offline() {
    // The listing runs the real server binary; build it when missing.
    workspace_binary("harnx-openapi-tools").expect("build harnx-openapi-tools");

    let root = tempfile::tempdir().unwrap();
    let package = root.path().join("packages").join(PACKAGE);
    copy_dir(
        &workspace_root().join("example_config").join(PACKAGE),
        &package,
    );
    rewrite_server_config(&package.join("tool_servers").join("jira.yaml"));

    let _config_dir = EnvVarGuard::set("HARNX_CONFIG_DIR", root.path());
    let mut options = CheckOptions::new(root.path().to_path_buf());
    options.check_tools = true;
    let report = check_config_dir(&options).await.unwrap();

    assert!(
        report.summary.files_checked > 0,
        "the package must be checked: {report:#?}"
    );
    let errors: Vec<_> = report
        .findings
        .iter()
        .filter(|finding| {
            finding.severity == Severity::Error
                || finding.code == Code::CommandNotFound
                || finding.code == Code::ToolUnverified
                || finding.code == Code::UnknownTool
        })
        .collect();
    assert!(
        errors.is_empty(),
        "offline validate must check cleanly with the server listed:\n{}",
        report.render_text()
    );
    assert_eq!(
        report.summary.tools_unverified, 0,
        "every tool ref must have been checked against the listing"
    );
}

#[tokio::test]
async fn configured_validation_reports_parse_failure_without_echoing_argument_value() {
    workspace_binary("harnx-openapi-tools").expect("build harnx-openapi-tools");

    let root = tempfile::tempdir().unwrap();
    let package = root.path().join("packages").join(PACKAGE);
    copy_dir(
        &workspace_root().join("example_config").join(PACKAGE),
        &package,
    );
    let server_config = package.join("tool_servers").join("jira.yaml");
    rewrite_server_config(&server_config);
    let existing = fs::read_to_string(&server_config).unwrap();
    let secret = "validation-inline-secret-sentinel";
    fs::write(
        &server_config,
        format!("{existing}  - --unknown-option={secret}\n"),
    )
    .unwrap();

    let _config_dir = EnvVarGuard::set("HARNX_CONFIG_DIR", root.path());
    let mut options = CheckOptions::new(root.path().to_path_buf());
    options.check_tools = true;
    let report = check_config_dir(&options).await.unwrap();
    let listing_failure = report
        .findings
        .iter()
        .find(|finding| finding.code == Code::ToolUnverified)
        .expect("configured tool listing failure must be reported");

    assert!(
        listing_failure.message.contains("exited with code 1"),
        "failure status must remain useful: {}",
        listing_failure.message
    );
    assert!(
        listing_failure.message.contains("unknown option"),
        "static parse diagnostic must remain useful: {}",
        listing_failure.message
    );
    assert!(
        !report.render_text().contains(secret),
        "configured validation leaked inline argv value:\n{}",
        report.render_text()
    );
}
