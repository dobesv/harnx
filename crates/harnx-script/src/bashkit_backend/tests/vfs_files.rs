//! `ScriptRun::vfs_files`: files a run leaves in its in-memory filesystem.

use super::*;

async fn run_with(script: &str, limits: ScriptLimits, fs_mounts: Vec<FsMount>) -> ScriptRun {
    tokio::time::timeout(
        Duration::from_secs(5),
        BashKitBackend.run(crate::ScriptRequest {
            env: Default::default(),
            script,
            python_functions: None,
            limits,
            commands: vec![],
            fs_mounts,
            cancel: CancellationToken::new(),
        }),
    )
    .await
    .expect("run hung")
}

#[tokio::test]
async fn lists_files_left_behind_sorted() {
    let result = run("echo x > /tmp/a; mkdir -p /tmp/d; echo y > /tmp/d/b").await;
    assert_eq!(result.status, ScriptStatus::Ok, "{result:?}");
    assert_eq!(result.vfs_files, ["/tmp/a", "/tmp/d/b"]);
}

#[tokio::test]
async fn relative_paths_and_other_directories_are_listed() {
    let result = run("echo x > rel; mkdir -p /work; echo y > /work/z; mkdir /tmp/empty").await;
    assert_eq!(result.vfs_files, ["/tmp/rel", "/work/z"]);
}

#[tokio::test]
async fn nothing_listed_without_leftover_files() {
    assert!(run("echo hi").await.vfs_files.is_empty());
    assert!(run("echo x > /tmp/a; rm /tmp/a").await.vfs_files.is_empty());
    // Writes to device files leave nothing new behind.
    assert!(run("echo x > /dev/null").await.vfs_files.is_empty());
}

#[tokio::test]
async fn failed_runs_still_list_files() {
    let result = run("echo x > /tmp/a; exit 3").await;
    assert_eq!(result.exit_code, 3);
    assert_eq!(result.status, ScriptStatus::Error);
    assert_eq!(result.vfs_files, ["/tmp/a"]);

    let result = run("echo x > /tmp/a; false; echo unreachable").await;
    assert_eq!(result.exit_code, 1);
    assert_eq!(result.vfs_files, ["/tmp/a"]);
}

#[tokio::test]
async fn mounted_files_are_not_listed() {
    let mounted = Arc::new(InMemoryFs::new());
    mounted.add_file("/known.txt", b"seed", 0o644);
    let result = run_with(
        "ls /data/known.txt; echo y > /data/written; echo x > /tmp/a",
        ScriptLimits::default(),
        vec![FsMount {
            path: "/data".into(),
            fs: mounted.clone(),
        }],
    )
    .await;
    assert_eq!(result.status, ScriptStatus::Ok, "{result:?}");
    assert_eq!(result.stdout, "/data/known.txt\n");
    // The mount really is enumerable, so the root walk is what excludes it.
    let names: Vec<_> = mounted
        .read_dir(Path::new("/"))
        .await
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .filter(|name| name != "tmp" && name != "home" && name != "dev")
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
    assert_eq!(result.vfs_files, ["/tmp/a"]);
}

#[tokio::test]
async fn cancelled_run_lists_nothing() {
    let command = ProbeCommand::new(Behavior::Pending);
    let token = CancellationToken::new();
    let task = start_probe("echo x > /tmp/a; probe", &command, token.clone()).await;
    token.cancel();
    let result = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.status, ScriptStatus::Cancelled, "{result:?}");
    assert_eq!(result.exit_code, 130);
    command.assert_stopped();
    assert!(result.vfs_files.is_empty(), "{result:?}");
}

#[tokio::test]
async fn timed_out_run_lists_nothing() {
    let command = ProbeCommand::new(Behavior::Pending);
    let result = run_probe_with_timeout("echo x > /tmp/a; probe", &command).await;
    assert_timeout(&result);
    command.assert_single_stopped();
    assert!(result.vfs_files.is_empty(), "{result:?}");
}

#[tokio::test]
async fn python_time_limit_lists_nothing() {
    // Monty's own limit ends the run with exit 124 before the run deadline
    // fires; the worker normalizes that to a timeout.
    let result = run_with(
        "echo x > /tmp/a; python3 -c 'while True: pass'",
        ScriptLimits {
            timeout_secs: 1,
            ..Default::default()
        },
        vec![],
    )
    .await;
    assert_timeout(&result);
    assert!(result.vfs_files.is_empty(), "{result:?}");
}

struct StopCommand;

#[async_trait]
impl ScriptCommand for StopCommand {
    fn name(&self) -> &str {
        "stop"
    }

    async fn run(
        &self,
        _args: &[String],
        _stdin: Option<&[u8]>,
        ctx: ScriptCommandContext<'_>,
    ) -> Result<ScriptCommandOutput, String> {
        ctx.control.stop();
        Ok(ScriptCommandOutput::default())
    }
}

#[tokio::test]
async fn host_stopped_run_lists_nothing() {
    let result = BashKitBackend
        .run(crate::ScriptRequest {
            env: Default::default(),
            script: "echo x > /tmp/a; stop; echo after",
            python_functions: None,
            limits: ScriptLimits::default(),
            commands: vec![Arc::new(StopCommand)],
            fs_mounts: vec![],
            cancel: CancellationToken::new(),
        })
        .await;
    assert_eq!(result.status, ScriptStatus::Stopped, "{result:?}");
    assert_eq!(result.exit_code, 130);
    assert!(result.vfs_files.is_empty(), "{result:?}");
}

#[test]
fn script_run_json_without_vfs_files_deserializes() {
    let run: ScriptRun = serde_json::from_value(serde_json::json!({
        "stdout": "",
        "stderr": "",
        "exit_code": 0,
        "stdout_truncated": false,
        "stderr_truncated": false,
        "limit_hit": null,
        "status": "ok",
    }))
    .unwrap();
    assert!(run.vfs_files.is_empty());
    // Empty lists stay out of serialized output; non-empty ones round-trip.
    assert!(serde_json::to_value(&run)
        .unwrap()
        .get("vfs_files")
        .is_none());
    let listed = ScriptRun {
        vfs_files: vec!["/tmp/a".into()],
        ..run
    };
    let value = serde_json::to_value(&listed).unwrap();
    assert_eq!(value["vfs_files"], serde_json::json!(["/tmp/a"]));
    let back: ScriptRun = serde_json::from_value(value).unwrap();
    assert_eq!(back.vfs_files, ["/tmp/a"]);
}
