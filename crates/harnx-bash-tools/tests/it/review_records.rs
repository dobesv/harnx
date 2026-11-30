//! Run the shipped helper's behavioral suite in CI, including real Git inputs.

#[test]
fn review_state_git_and_coverage_contracts() {
    let package = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/pantheon/scripts/test_review_state.py");
    let python = if cfg!(windows) { "python" } else { "python3" };
    let output = std::process::Command::new(python)
        .arg(package)
        .arg("-v")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .expect("run review helper tests");
    assert!(
        output.status.success(),
        "review helper suite failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("test_findings_get_stable_ids"),
        "the helper suite must discover and run its behavioral tests"
    );
}
