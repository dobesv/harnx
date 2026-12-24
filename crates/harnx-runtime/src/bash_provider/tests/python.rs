use super::*;

#[tokio::test]
async fn python_processes_tool_output_from_vfs_without_tool_bridge() {
    let inner = FakeProvider::new();
    let (bash, _slot, _ctx) = harness(inner.clone(), vec![]);
    let output = ok(run(
        &bash,
        "fs_read --path a > /tmp/result; python3 - <<'EOF'\nprint(open('/tmp/result').read().strip())\nprint(sum(range(10)))\nEOF",
        &create_abort_signal(),
    ).await);
    assert_eq!(output.value["stdout"], "fs_read:a\n45\n");
    assert_eq!(output.value["status"], "ok");
    assert_eq!(output.value["trace"].as_array().unwrap().len(), 1);
    let error = recoverable(
        run(
            &bash,
            "python3 -c 'fs_read(path=\"a\")'",
            &create_abort_signal(),
        )
        .await,
        "Python tool call",
    );
    let partial = partial_result_of(&error).unwrap();
    assert_eq!(partial["status"], "error");
    assert!(
        partial["stderr"]
            .as_str()
            .unwrap()
            .contains("NameError: unregistered Python host function: fs_read"),
        "{partial}"
    );
    assert!(partial["trace"].as_array().unwrap().is_empty());
    assert_eq!(inner.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn python_memory_limit_is_recoverable_with_clear_partial_stderr() {
    let (bash, _slot, _ctx) = harness(FakeProvider::new(), vec![]);
    let error = recoverable(
        run(
            &bash,
            "echo before; python3 -c 'x = [0] * 100000000'; echo after",
            &create_abort_signal(),
        )
        .await,
        "Python memory limit",
    );
    let partial = partial_result_of(&error).unwrap();
    assert_eq!(partial["status"], "error");
    assert_eq!(partial["exit_code"], 1);
    assert_eq!(partial["stdout"], "before\n");
    assert!(
        partial["stderr"]
            .as_str()
            .unwrap()
            .contains("MemoryError: memory limit exceeded"),
        "{partial}"
    );
}

struct LoopEntry(tokio::sync::Semaphore);

#[async_trait::async_trait]
impl harnx_script::fs_attachments::AttachmentFetcher for LoopEntry {
    async fn fetch(&self, _cid: &str, _max_bytes: u64) -> std::io::Result<Vec<u8>> {
        self.0.add_permits(1);
        Ok(vec![1])
    }

    async fn size(&self, _cid: &str) -> std::io::Result<Option<u64>> {
        Ok(Some(1))
    }
}

/// Starts `fs_read`, then a Python busy loop, and returns once the loop is
/// running.
async fn start_busy_python(
    timeout_secs: u64,
    abort: &AbortSignal,
) -> tokio::task::JoinHandle<Result<ToolProviderOutput, ToolError>> {
    let entered = Arc::new(LoopEntry(tokio::sync::Semaphore::new(0)));
    let (bash, _slot, _ctx) =
        harness_with_attachments(FakeProvider::new(), vec![], Some(entered.clone()));
    let abort = abort.clone();
    let task = tokio::spawn(async move {
        bash.call_tool(
            BASH_TOOL_NAME,
            json!({
                "script": "fs_read --path a; python3 - <<'EOF'\nfirst = True\nwhile True:\n if first:\n  first = False\n  open('/attachments/cid:media:agent/session/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa').read()\nEOF",
                "timeout_secs": timeout_secs,
            }),
            &abort,
        )
        .await
    });
    // This VFS read occurs inside the first loop iteration, not before Python.
    tokio::time::timeout(CI_SAFE_TIMEOUT, entered.0.acquire())
        .await
        .expect("Python loop did not start")
        .unwrap()
        .forget();
    task
}

#[tokio::test]
async fn python_timeout_keeps_partial_output_and_limit_metadata() {
    tokio::time::pause();
    let task = start_busy_python(PAUSED_CLOCK_TIMEOUT_SECS, &create_abort_signal()).await;
    pass_run_deadline().await;
    let result = tokio::time::timeout(CI_SAFE_TIMEOUT, task)
        .await
        .expect("Python hung past run timeout")
        .unwrap();
    let error = recoverable(result, "Python timeout");
    let partial = partial_result_of(&error).unwrap();
    assert_eq!(partial["status"], "timed_out", "{partial}");
    assert_eq!(partial["exit_code"], 124);
    assert!(!partial["limit_hit"].is_null(), "{partial}");
    assert_eq!(partial["error"], partial["limit_hit"], "{partial}");
    assert!(partial["stdout"].as_str().unwrap().contains("fs_read:a"));
    assert_eq!(partial["trace"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn python_parent_abort_stops_busy_loop() {
    let abort = create_abort_signal();
    // No run deadline, so only the abort can end the loop.
    let task = start_busy_python(0, &abort).await;
    abort.set_ctrlc();
    let result = tokio::time::timeout(CI_SAFE_TIMEOUT, task)
        .await
        .expect("Python ignored parent abort")
        .unwrap();
    let error = fatal(result, "parent abort during Python");
    let partial = partial_result_of(&error).unwrap();
    assert_eq!(partial["status"], "cancelled", "{partial}");
    assert_eq!(partial["exit_code"], 130);
    assert_eq!(partial["trace"].as_array().unwrap().len(), 1);
}
