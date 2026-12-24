use std::{
    path::Path,
    sync::{atomic::AtomicUsize, atomic::Ordering, Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use tokio::sync::{Barrier, Semaphore};

use super::{execution_limits, BashKitBackend, NO_DEADLINE};
use crate::{
    CancellationToken, FileSystem, FsMount, InMemoryFs, ReadOnlyFs, ScriptBackend, ScriptCommand,
    ScriptCommandContext, ScriptCommandOutput, ScriptLimits, ScriptRun, ScriptStatus,
};

mod env;
mod host;
mod nesting;
mod python;
mod vfs_files;
mod worker;

/// Longest a test waits for something that must happen. It only catches a hang,
/// so no assertion may depend on it. It stays below the 4 minutes after which
/// nextest kills these tests, so a hang still fails with the test's own message.
const CI_SAFE_TIMEOUT: Duration = Duration::from_secs(60);

/// A run deadline that only `pass_run_deadline` reaches: it is longer than
/// nextest lets a test live.
const PAUSED_CLOCK_LIMITS_SECS: u64 = 600;

/// Limits for a run whose deadline the test controls. The caller must have
/// paused the clock before starting the run, on a current-thread runtime. Tokio
/// does not advance a paused clock by itself while the run's blocking worker is
/// alive, so a slow machine cannot spend the deadline before the script gets
/// where the test needs it.
fn paused_clock_limits() -> ScriptLimits {
    ScriptLimits {
        timeout_secs: PAUSED_CLOCK_LIMITS_SECS,
        ..Default::default()
    }
}

/// Moves the paused clock to the deadline of `paused_clock_limits`, then lets
/// time run again so that `CI_SAFE_TIMEOUT` works while the run stops.
async fn pass_run_deadline() {
    tokio::time::advance(Duration::from_secs(PAUSED_CLOCK_LIMITS_SECS)).await;
    tokio::time::resume();
}

async fn run(script: &str) -> ScriptRun {
    BashKitBackend
        .run(crate::ScriptRequest {
            env: Default::default(),
            script,
            python_functions: None,
            limits: ScriptLimits::default(),
            commands: vec![],
            fs_mounts: vec![],
            cancel: CancellationToken::new(),
        })
        .await
}

#[tokio::test]
async fn echo_pipe_jq_rg_on_vfs_files() {
    let result = run(r#"echo '{"items":["forge","anvil"]}' > data.json
jq -r '.items[]' data.json | rg '^forge$' > selected
cat selected
pwd"#)
    .await;
    assert_eq!(result.status, ScriptStatus::Ok, "{result:?}");
    assert_eq!(result.stdout, "forge\n/tmp\n");
    assert_eq!(result.exit_code, 0);
}

#[tokio::test]
async fn mounts_are_binary_safe_and_can_be_read_only() {
    let fs = Arc::new(InMemoryFs::new());
    fs.write_file(Path::new("/blob"), &[0, 1, 2, 255])
        .await
        .unwrap();
    let result = BashKitBackend
        .run(crate::ScriptRequest {
            env: Default::default(),
            script: "base64 -w0 /attachments/blob; echo; echo fail > /attachments/blob",
            python_functions: None,
            limits: ScriptLimits::default(),
            commands: vec![],
            fs_mounts: vec![FsMount {
                path: "/attachments".into(),
                fs: Arc::new(ReadOnlyFs::new(fs.clone())),
            }],
            cancel: CancellationToken::new(),
        })
        .await;
    assert_eq!(result.stdout, "AAEC/w==\n");
    assert_eq!(result.status, ScriptStatus::Error, "{result:?}");
    assert_eq!(
        fs.read_file(Path::new("/blob")).await.unwrap(),
        [0, 1, 2, 255]
    );
}

#[tokio::test]
async fn errexit_default_and_script_opt_out() {
    let failed = run("echo before; false; echo after").await;
    assert_eq!(failed.status, ScriptStatus::Error);
    assert_eq!(failed.stdout, "before\n");
    assert_eq!(failed.exit_code, 1);
    let opted_out = run("set +e; false; echo after").await;
    assert_eq!(opted_out.stdout, "after\n");
    assert_eq!(opted_out.status, ScriptStatus::Ok);
}

#[tokio::test]
async fn each_run_has_fresh_shell_files_and_cancel_flag() {
    let token = CancellationToken::new();
    token.cancel();
    let cancelled = BashKitBackend
        .run(crate::ScriptRequest {
            env: Default::default(),
            script: "echo should-not-run",
            python_functions: None,
            limits: ScriptLimits::default(),
            commands: vec![],
            fs_mounts: vec![],
            cancel: token,
        })
        .await;
    assert_eq!(cancelled.status, ScriptStatus::Cancelled);
    assert!(cancelled.stdout.is_empty());
    assert_eq!(
        run("echo secret > file; export SECRET=secret")
            .await
            .exit_code,
        0
    );
    let next = run("echo \"${SECRET-unset}\"; test ! -e file").await;
    assert_eq!(next.stdout, "unset\n");
    assert_eq!(next.status, ScriptStatus::Ok);
}

#[tokio::test]
async fn host_files_and_network_are_unavailable() {
    let names = BashKitBackend.builtin_names();
    for name in ["curl", "wget", "http"] {
        assert!(!names.iter().any(|n| n == name), "unexpected {name}");
        let result = run(&format!("{name} https://127.0.0.1:1/")).await;
        assert_eq!(result.exit_code, 127, "{result:?}");
    }
    // `/etc/hostname` is a virtual rootfs file, not the host's hostname.
    assert_eq!(run("cat /etc/hostname").await.stdout, "bashkit-sandbox\n");
    let host_file = std::env::current_exe().unwrap();
    let quoted = host_file.to_string_lossy().replace('\'', "'\\''");
    let result = run(&format!("cat '{quoted}'")).await;
    assert_ne!(result.exit_code, 0, "{result:?}");
}

#[test]
fn wall_time_overrides_bashkit_default_and_zero_disables_it() {
    assert_eq!(
        execution_limits(&ScriptLimits::default()).timeout,
        Duration::from_secs(86_400)
    );
    let limits = ScriptLimits {
        timeout_secs: 0,
        ..Default::default()
    };
    assert_eq!(execution_limits(&limits).timeout, NO_DEADLINE);
    let limits = ScriptLimits {
        timeout_secs: u64::MAX,
        ..Default::default()
    };
    assert_eq!(execution_limits(&limits).timeout, NO_DEADLINE);
}

#[tokio::test]
async fn command_limit_is_reported_with_partial_output() {
    let result = BashKitBackend
        .run(crate::ScriptRequest {
            env: Default::default(),
            script: "echo before\necho middle\necho after",
            python_functions: None,
            limits: ScriptLimits {
                max_commands: 3,
                ..Default::default()
            },
            commands: vec![],
            fs_mounts: vec![],
            cancel: CancellationToken::new(),
        })
        .await;
    assert_eq!(result.status, ScriptStatus::Error, "{result:?}");
    assert!(result.limit_hit.is_some(), "{result:?}");
    assert!(result.stdout.starts_with("before\n"), "{result:?}");
    assert!(!result.stdout.contains("after"));
}

#[tokio::test]
async fn output_caps_report_truncation_and_keep_utf8_valid() {
    let result = BashKitBackend
        .run(crate::ScriptRequest {
            env: Default::default(),
            script: "printf 'éééé'; printf 'abcdef' >&2",
            python_functions: None,
            limits: ScriptLimits {
                max_stdout_bytes: 5,
                max_stderr_bytes: 3,
                ..Default::default()
            },
            commands: vec![],
            fs_mounts: vec![],
            cancel: CancellationToken::new(),
        })
        .await;
    assert_capped_stream(&result.stdout, result.stdout_truncated, 5);
    assert_capped_stream(&result.stderr, result.stderr_truncated, 3);
    assert!(result.limit_hit.is_some());
}

#[tokio::test]
async fn syntax_error_reports_error() {
    let result = run("echo before\nif").await;
    assert_eq!(result.status, ScriptStatus::Error);
    assert_eq!(result.exit_code, 2, "{result:?}");
    assert!(result.stderr.contains("syntax error"), "{result:?}");
}

fn assert_capped_stream(text: &str, truncated: bool, max_bytes: usize) {
    assert!(text.len() <= max_bytes, "{text:?}");
    assert!(truncated, "{text:?}");
}

fn block_worker_pool(
    runtime: &tokio::runtime::Runtime,
) -> (std::sync::mpsc::Sender<()>, tokio::task::JoinHandle<()>) {
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let (started, ready) = std::sync::mpsc::channel();
    let blocker = runtime.spawn_blocking(move || {
        started.send(()).unwrap();
        let _ = wait.recv();
    });
    ready.recv_timeout(CI_SAFE_TIMEOUT).unwrap();
    (release, blocker)
}

fn assert_timeout(result: &ScriptRun) {
    assert_eq!(result.status, ScriptStatus::TimedOut, "{result:?}");
    assert_eq!(result.exit_code, 124);
    assert!(result.limit_hit.is_some());
}

enum Behavior {
    Barrier(Barrier),
    Pending,
    Fatal,
}

struct ProbeCommand {
    behavior: Behavior,
    active: Arc<AtomicUsize>,
    started: Semaphore,
    tokens: Mutex<Vec<CancellationToken>>,
}

impl ProbeCommand {
    /// Waits for one `probe` to start. A test that paused the clock gets no
    /// timeout from this, and nextest's limit catches a hang instead.
    async fn wait_started(&self) {
        tokio::time::timeout(CI_SAFE_TIMEOUT, self.started.acquire())
            .await
            .expect("probe did not start")
            .unwrap()
            .forget();
    }

    fn assert_single_stopped(&self) {
        assert_eq!(self.active.load(Ordering::SeqCst), 0);
        assert_eq!(self.tokens.lock().unwrap().len(), 1);
        assert!(self.tokens.lock().unwrap()[0].is_cancelled());
    }

    fn assert_first_stopped(&self) {
        assert_eq!(self.active.load(Ordering::SeqCst), 0);
        assert!(self.tokens.lock().unwrap()[0].is_cancelled());
    }

    fn assert_stopped(&self) {
        assert_eq!(
            self.active.load(Ordering::SeqCst),
            0,
            "orphan command future"
        );
        assert!(self
            .tokens
            .lock()
            .unwrap()
            .iter()
            .all(CancellationToken::is_cancelled));
    }

    fn new(behavior: Behavior) -> Arc<Self> {
        Arc::new(Self {
            behavior,
            active: Arc::new(AtomicUsize::new(0)),
            started: Semaphore::new(0),
            tokens: Mutex::new(vec![]),
        })
    }
}

struct ActiveGuard(Arc<AtomicUsize>);
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl ScriptCommand for ProbeCommand {
    fn name(&self) -> &str {
        "probe"
    }

    async fn run(
        &self,
        args: &[String],
        stdin: Option<&[u8]>,
        ctx: ScriptCommandContext<'_>,
    ) -> Result<ScriptCommandOutput, String> {
        self.active.fetch_add(1, Ordering::SeqCst);
        let _guard = ActiveGuard(self.active.clone());
        self.tokens.lock().unwrap().push(ctx.cancel);
        self.started.add_permits(1);
        match &self.behavior {
            Behavior::Barrier(barrier) => {
                barrier.wait().await;
                // Reaching this point requires two simultaneous invocations.
                assert_eq!(ctx.cwd, Path::new("/tmp"));
                assert_eq!(args, ["--flag"]);
                assert!(stdin.is_none());
                Ok(ScriptCommandOutput {
                    stdout: "overlapped\n".into(),
                    ..Default::default()
                })
            }
            Behavior::Pending => std::future::pending().await,
            Behavior::Fatal => Err("fatal inner call".into()),
        }
    }
}

#[tokio::test]
async fn background_wait_registered_async_commands_overlap() {
    let command = ProbeCommand::new(Behavior::Barrier(Barrier::new(2)));
    let result = tokio::time::timeout(
        CI_SAFE_TIMEOUT,
        BashKitBackend.run(crate::ScriptRequest {
            env: Default::default(),
            script: "probe --flag & probe --flag & wait",
            python_functions: None,
            limits: ScriptLimits::default(),
            commands: vec![command.clone()],
            fs_mounts: vec![],
            cancel: CancellationToken::new(),
        }),
    )
    .await
    .expect("commands ran sequentially");
    assert_eq!(result.status, ScriptStatus::Ok, "{result:?}");
    assert_eq!(result.stdout.matches("overlapped").count(), 2);
    assert_eq!(command.active.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn cancel_mid_loop_stops_without_orphan_jobs() {
    let command = ProbeCommand::new(Behavior::Pending);
    let token = CancellationToken::new();
    let c = command.clone();
    let t = token.clone();
    let task = tokio::spawn(async move {
        BashKitBackend
            .run(crate::ScriptRequest {
                env: Default::default(),
                script: "probe & probe & while true; do sleep 0.01; done",
                python_functions: None,
                limits: ScriptLimits::default(),
                commands: vec![c],
                fs_mounts: vec![],
                cancel: t,
            })
            .await
    });
    tokio::time::timeout(CI_SAFE_TIMEOUT, command.started.acquire_many(2))
        .await
        .unwrap()
        .unwrap()
        .forget();
    token.cancel();
    let result = tokio::time::timeout(CI_SAFE_TIMEOUT, task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.status, ScriptStatus::Cancelled, "{result:?}");
    assert_eq!(result.exit_code, 130);
    command.assert_stopped();
}

async fn start_probe(
    script: &'static str,
    command: &Arc<ProbeCommand>,
    cancel: CancellationToken,
) -> tokio::task::JoinHandle<ScriptRun> {
    start_probe_with_limits(script, command, cancel, ScriptLimits::default()).await
}

/// Starts `script` and returns once its `probe` command is running.
async fn start_probe_with_limits(
    script: &'static str,
    command: &Arc<ProbeCommand>,
    cancel: CancellationToken,
    limits: ScriptLimits,
) -> tokio::task::JoinHandle<ScriptRun> {
    let task_command = command.clone();
    let task = tokio::spawn(async move {
        BashKitBackend
            .run(crate::ScriptRequest {
                env: Default::default(),
                script,
                python_functions: None,
                limits,
                commands: vec![task_command],
                fs_mounts: vec![],
                cancel,
            })
            .await
    });
    command.wait_started().await;
    task
}

#[tokio::test]
async fn cancel_interrupts_pending_foreground_command() {
    let command = ProbeCommand::new(Behavior::Pending);
    let token = CancellationToken::new();
    let task = start_probe("echo before; probe", &command, token.clone()).await;
    token.cancel();
    let result = tokio::time::timeout(CI_SAFE_TIMEOUT, task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.status, ScriptStatus::Cancelled, "{result:?}");
    assert_eq!(result.stdout, "before\n");
    assert_eq!(command.active.load(Ordering::SeqCst), 0);
}

/// Runs `script` and passes its deadline once its `probe` command is running.
async fn run_probe_until_deadline(script: &'static str, command: &Arc<ProbeCommand>) -> ScriptRun {
    tokio::time::pause();
    let cancel = CancellationToken::new();
    let task = start_probe_with_limits(script, command, cancel, paused_clock_limits()).await;
    pass_run_deadline().await;
    tokio::time::timeout(CI_SAFE_TIMEOUT, task)
        .await
        .expect("run ignored its deadline")
        .unwrap()
}

#[tokio::test]
async fn timeout_reports_limit_and_drops_background_jobs() {
    let command = ProbeCommand::new(Behavior::Pending);
    let result = run_probe_until_deadline("echo before; probe & sleep 100; wait", &command).await;
    assert_timeout(&result);
    assert_eq!(result.stdout, "before\n");
    command.assert_single_stopped();
}

#[tokio::test]
async fn dropping_run_cleans_up_pending_jobs_and_signals_command_work() {
    let command = ProbeCommand::new(Behavior::Pending);
    let external = CancellationToken::new();
    let task = start_probe("probe & sleep 100", &command, external.clone()).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    // The blocking interpreter drops its command futures at the next checkpoint.
    tokio::time::timeout(CI_SAFE_TIMEOUT, async {
        while command.active.load(Ordering::SeqCst) != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("orphan command after caller drop");
    command.assert_first_stopped();
    assert!(
        !external.is_cancelled(),
        "run must not cancel caller's token"
    );
}

#[tokio::test]
async fn fatal_registered_command_stops_even_with_errexit_disabled() {
    for script in [
        "set +e; probe; echo after",
        "set +e; probe & wait; echo after",
    ] {
        let result = BashKitBackend
            .run(crate::ScriptRequest {
                env: Default::default(),
                script,
                python_functions: None,
                limits: ScriptLimits::default(),
                commands: vec![ProbeCommand::new(Behavior::Fatal)],
                fs_mounts: vec![],
                cancel: CancellationToken::new(),
            })
            .await;
        assert_eq!(result.status, ScriptStatus::Error, "{result:?}");
        assert!(result.stderr.contains("fatal inner call"), "{result:?}");
        assert!(!result.stdout.contains("after"), "{result:?}");
    }
}

struct InspectCommand;

#[async_trait]
impl ScriptCommand for InspectCommand {
    fn name(&self) -> &str {
        "inspect"
    }

    async fn run(
        &self,
        args: &[String],
        stdin: Option<&[u8]>,
        ctx: ScriptCommandContext<'_>,
    ) -> Result<ScriptCommandOutput, String> {
        if args == ["--fail"] {
            return Ok(ScriptCommandOutput {
                stderr: "ordinary failure\n".into(),
                exit_code: 7,
                ..Default::default()
            });
        }
        assert_eq!(args, ["two words"]);
        assert_eq!(stdin, Some(b"one\ntwo\n".as_slice()));
        assert_eq!(ctx.env.get("MODE").map(String::as_str), Some("inspect"));
        assert_eq!(ctx.cwd, Path::new("/tmp"));
        assert_eq!(
            ctx.fs.read_file(Path::new("/tmp/input.txt")).await.unwrap(),
            b"fixture\n"
        );
        assert!(!ctx.cancel.is_cancelled());
        Ok(ScriptCommandOutput {
            stdout: "{\"value\":\"two words\"}\n".into(),
            ..Default::default()
        })
    }
}

#[tokio::test]
async fn registered_command_receives_args_stdin_env_and_vfs_in_a_pipeline() {
    // Exercise the object-safe backend interface used by runtime callers too.
    let backend: &dyn ScriptBackend = &BashKitBackend;
    let result = backend.run(crate::ScriptRequest { env: Default::default(), script: "export MODE=inspect\necho fixture > input.txt\nprintf 'one\\ntwo\\n' | inspect 'two words' | jq -r '.value'", python_functions: None, limits: ScriptLimits::default(), commands: vec![Arc::new(InspectCommand)], fs_mounts: vec![], cancel: CancellationToken::new() }).await;
    assert_eq!(result.status, ScriptStatus::Ok, "{result:?}");
    assert_eq!(result.stdout, "two words\n");
    assert!(result.stderr.is_empty());
}

#[tokio::test]
async fn registered_command_nonzero_exit_is_recoverable_with_set_plus_e() {
    let result = BashKitBackend
        .run(crate::ScriptRequest {
            env: Default::default(),
            script: "set +e; inspect --fail; echo $?",
            python_functions: None,
            limits: ScriptLimits::default(),
            commands: vec![Arc::new(InspectCommand)],
            fs_mounts: vec![],
            cancel: CancellationToken::new(),
        })
        .await;
    assert_eq!(result.status, ScriptStatus::Ok, "{result:?}");
    assert_eq!(result.stdout, "7\n");
    assert_eq!(result.stderr, "ordinary failure\n");
}

mod capture_errors;
