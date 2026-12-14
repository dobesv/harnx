//! Exercise the plan publisher with real Git snapshots and a local bare origin.

#[test]
fn plan_snapshot_includes_linked_visuals() {
    let suite = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/pantheon/scripts/test_publish_plan.py");
    let python = if cfg!(windows) { "python" } else { "python3" };
    let output = std::process::Command::new(python)
        .arg(suite)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output()
        .expect("run plan publisher tests");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
