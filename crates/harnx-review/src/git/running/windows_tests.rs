// SPDX-License-Identifier: MIT OR Apache-2.0

use super::Running;
use std::{
    fs::{File, OpenOptions},
    io::Write,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, OwnedHandle},
    },
    path::Path,
    process::Stdio,
    time::Duration,
};
use windows::Win32::{
    Foundation::{ERROR_SHARING_VIOLATION, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::WaitForSingleObject,
};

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
        // LockFileEx byte-range locks can be released lazily after process exit.
        // Denied sharing instead tests whether the helper's file handle is closed.
        let owned = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(root.join("owned"))
            .unwrap();
        std::fs::write(root.join("ready.tmp"), std::process::id().to_string()).unwrap();
        std::fs::rename(root.join("ready.tmp"), root.join("ready")).unwrap();
        std::thread::sleep(Duration::from_secs(120));
        drop(owned);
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
    let deadline = std::time::Instant::now() + READY_TIMEOUT;
    while !root.join("ready").exists() {
        assert!(child.try_wait().unwrap().is_none(), "helper exited early");
        assert!(std::time::Instant::now() < deadline, "helper not ready");
        std::thread::sleep(READY_POLL);
    }
    match mode.as_str() {
        "success" => std::process::exit(0),
        "failure" => std::process::exit(7),
        "output" => {
            let deadline = std::time::Instant::now() + READY_TIMEOUT;
            while !root.join("go").exists() {
                assert!(std::time::Instant::now() < deadline, "parent not ready");
                std::thread::sleep(READY_POLL);
            }
            println!("{}", "x".repeat(8192));
            std::io::stdout().flush().unwrap();
            std::thread::sleep(Duration::from_secs(120));
        }
        "running" => {
            std::thread::sleep(Duration::from_secs(120));
            child.wait().unwrap();
        }
        _ => panic!("unknown helper mode"),
    }
}

async fn ready(root: &Path) -> OwnedHandle {
    tokio::time::timeout(READY_TIMEOUT, async {
        while !root.join("ready").exists() {
            tokio::time::sleep(READY_POLL).await;
        }
    })
    .await
    .expect("grandchild must own the sentinel before testing shutdown");
    let pid = std::fs::read_to_string(root.join("ready"))
        .unwrap()
        .parse()
        .unwrap();
    let process = super::job::open_process(pid)
        .unwrap()
        .expect("helper exited early");
    // SAFETY: process owns a synchronization-capable process handle.
    assert_eq!(
        unsafe { WaitForSingleObject(HANDLE(process.as_raw_handle()), 0) },
        WAIT_TIMEOUT
    );
    let error = File::open(root.join("owned")).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(ERROR_SHARING_VIOLATION.0 as i32));
    process
}

async fn spawn(root: &Path, mode: &str) -> (Running, OwnedHandle) {
    let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", HELPER, "--nocapture"])
        .env(MODE, mode)
        .env(ROOT, root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = Running::wrapped(crate::git::command::spawn_git(command).unwrap());
    let process = ready(root).await;
    (child, process)
}

fn assert_helpers_gone(root: &Path, process: &OwnedHandle) {
    // SAFETY: process remains owned through this nonblocking exit-state query.
    assert_eq!(
        unsafe { WaitForSingleObject(HANDLE(process.as_raw_handle()), 0) },
        WAIT_OBJECT_0,
        "job helper process has not finished exiting"
    );
    File::open(root.join("owned")).expect("job helper still holds its file");
}

#[tokio::test]
async fn leader_exit_reaps_entire_job_and_preserves_status() {
    for (mode, code) in [("success", 0), ("failure", 7)] {
        let root = tempfile::tempdir().unwrap();
        let (mut child, process) = spawn(root.path(), mode).await;
        let status = tokio::time::timeout(READY_TIMEOUT, child.wait())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status.code(), Some(code));
        // Keep Running alive: its Drop must not release the helper's file.
        assert_helpers_gone(root.path(), &process);
    }
}

#[tokio::test]
async fn timeout_or_output_failure_reaps_entire_job_before_returning() {
    for output_limit in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (mut child, process) = spawn(root.path(), "running").await;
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
            assert_eq!(result.unwrap().unwrap_err().code, "resource_limit");
        } else {
            assert!(result.is_err());
        }
        tokio::time::timeout(READY_TIMEOUT, child.stop())
            .await
            .unwrap()
            .unwrap();
        assert_helpers_gone(root.path(), &process);
    }
}

#[tokio::test]
async fn stopping_reaped_leader_still_waits_for_helpers() {
    let root = tempfile::tempdir().unwrap();
    let (mut child, process) = spawn(root.path(), "success").await;
    let Running::Wrapped(wrapped) = &mut child else {
        unreachable!()
    };
    wrapped.inner_mut().wait().await.unwrap();
    assert!(wrapped.id().is_none());
    tokio::time::timeout(READY_TIMEOUT, child.stop())
        .await
        .unwrap()
        .unwrap();
    assert_helpers_gone(root.path(), &process);
}

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\\', "/").replace('\'', "'\"'\"'"))
}

async fn execute_failure(output_limit: bool) {
    let root = tempfile::tempdir().unwrap();
    let exe = quote(std::env::current_exe().unwrap().to_str().unwrap());
    let path = quote(root.path().to_str().unwrap());
    let mode = if output_limit { "output" } else { "running" };
    // Use real Git's shell alias, not a test-only replacement for execute/spawn.
    // execute clears ambient environment, so pass fixture state inside the alias.
    let alias =
        format!("alias.harnx-tree=!{MODE}={mode} {ROOT}={path} {exe} --exact {HELPER} --nocapture");
    let limits = crate::config::Limits {
        git_timeout: READY_TIMEOUT,
        git_output_bytes: 4096,
        ..Default::default()
    };
    let git = crate::git::Git::new(limits, std::env::current_exe().unwrap(), false);
    let args = ["-c", alias.as_str(), "harnx-tree"];
    let run = git.run(None, &args, None, None);
    let drive = async {
        let process = ready(root.path()).await;
        if output_limit {
            std::fs::write(root.path().join("go"), b"emit").unwrap();
        } else {
            // Expire the command deadline only after positive helper readiness,
            // without a short wall-clock timeout racing native process startup.
            tokio::time::pause();
            tokio::time::advance(READY_TIMEOUT).await;
            tokio::time::resume();
        }
        process
    };
    let (result, process) =
        tokio::time::timeout(READY_TIMEOUT * 3, async { tokio::join!(run, drive) })
            .await
            .unwrap();
    assert_eq!(
        result.unwrap_err().code,
        if output_limit {
            "resource_limit"
        } else {
            "git_timeout"
        }
    );
    // No manual stop. This asserts Git::execute's shutdown wiring, before any
    // further await, retry, or TempDir cleanup can hide a surviving descendant.
    assert_helpers_gone(root.path(), &process);
}

#[tokio::test]
async fn execute_timeout_waits_for_job_helpers() {
    execute_failure(false).await;
}

#[tokio::test]
async fn execute_output_failure_waits_for_job_helpers() {
    execute_failure(true).await;
}
