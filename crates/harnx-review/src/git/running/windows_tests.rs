// SPDX-License-Identifier: MIT OR Apache-2.0

use super::Running;
use std::{fs::File, path::Path, process::Stdio, time::Duration};

const HELPER: &str = "git::running::windows_tests::helper";
const MODE: &str = "HARNX_REVIEW_TREE_TEST_MODE";
const ROOT: &str = "HARNX_REVIEW_TREE_TEST_ROOT";
const READY_TIMEOUT: Duration = Duration::from_secs(30);
const READY_POLL: Duration = Duration::from_millis(10);

#[test]
fn helper() {
    let Ok(mode) = std::env::var(MODE) else {
        return;
    };
    let root = std::path::PathBuf::from(std::env::var_os(ROOT).unwrap());
    if mode == "grandchild" {
        let lock = File::create(root.join("owned")).unwrap();
        lock.lock().unwrap();
        std::fs::write(root.join("ready"), b"locked").unwrap();
        std::thread::sleep(Duration::from_secs(120));
        drop(lock);
        return;
    }
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", HELPER, "--nocapture"])
        .env(MODE, "grandchild")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !root.join("ready").exists() {
        assert!(child.try_wait().unwrap().is_none(), "helper exited early");
        assert!(std::time::Instant::now() < deadline, "helper not ready");
        std::thread::sleep(Duration::from_millis(10));
    }
    match mode.as_str() {
        "success" => std::process::exit(0),
        "failure" => std::process::exit(7),
        "running" => {
            std::thread::sleep(Duration::from_secs(120));
            child.wait().unwrap();
        }
        _ => panic!("unknown helper mode"),
    }
}

async fn spawn(root: &Path, mode: &str) -> Running {
    let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", HELPER, "--nocapture"])
        .env(MODE, mode)
        .env(ROOT, root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = Running::Wrapped(crate::git::command::spawn_git(command).unwrap());
    tokio::time::timeout(READY_TIMEOUT, async {
        while !root.join("ready").exists() {
            tokio::time::sleep(READY_POLL).await;
        }
    })
    .await
    .expect("grandchild must acquire the sentinel before testing shutdown");
    let probe = File::open(root.join("owned")).unwrap();
    assert!(matches!(
        probe.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    child
}

fn assert_helpers_gone(root: &Path) {
    let probe = File::open(root.join("owned")).unwrap();
    probe.try_lock().expect("job helper still holds its file");
}

#[tokio::test]
async fn leader_exit_reaps_entire_job_and_preserves_status() {
    for (mode, code) in [("success", 0), ("failure", 7)] {
        let root = tempfile::tempdir().unwrap();
        let mut child = spawn(root.path(), mode).await;
        let status = tokio::time::timeout(READY_TIMEOUT, child.wait())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status.code(), Some(code));
        // Keep Running alive: its Drop must not be what releases the helper's file.
        assert_helpers_gone(root.path());
    }
}

#[tokio::test]
async fn timeout_or_output_failure_reaps_entire_job_before_returning() {
    for output_limit in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut child = spawn(root.path(), "running").await;
        let deadline = if output_limit {
            READY_TIMEOUT
        } else {
            Duration::from_millis(50)
        };
        let result = tokio::time::timeout(
            deadline,
            crate::git::io::collect(&mut child, if output_limit { 1 } else { 4096 }, None),
        )
        .await;
        if output_limit {
            assert!(result.unwrap().is_err());
        } else {
            assert!(result.is_err());
        }
        tokio::time::timeout(READY_TIMEOUT, child.stop())
            .await
            .unwrap();
        assert_helpers_gone(root.path());
    }
}

#[tokio::test]
async fn stopping_reaped_leader_still_waits_for_helpers() {
    let root = tempfile::tempdir().unwrap();
    let mut child = spawn(root.path(), "success").await;
    let Running::Wrapped(wrapped) = &mut child else {
        unreachable!()
    };
    wrapped.inner_mut().wait().await.unwrap();
    assert!(wrapped.id().is_none());
    tokio::time::timeout(READY_TIMEOUT, child.stop())
        .await
        .unwrap();
    assert_helpers_gone(root.path());
}
