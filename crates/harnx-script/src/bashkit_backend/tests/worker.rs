use super::*;
use std::future::Future;

struct PanicOnDrop;

impl Drop for PanicOnDrop {
    fn drop(&mut self) {
        panic!("command cleanup panicked at deadline");
    }
}

struct PanicDuringCleanup(Arc<Semaphore>);

#[async_trait]
impl ScriptCommand for PanicDuringCleanup {
    fn name(&self) -> &str {
        "panic_during_cleanup"
    }

    async fn run(
        &self,
        _args: &[String],
        _stdin: Option<&[u8]>,
        _ctx: ScriptCommandContext<'_>,
    ) -> Result<ScriptCommandOutput, String> {
        // Cancellation drops this pending future. Panic then, rather than race
        // a timer against the host deadline.
        let _guard = PanicOnDrop;
        self.0.add_permits(1);
        std::future::pending().await
    }
}

/// Asserts that a run which panicked while its deadline stopped it is a timeout
/// that still says what panicked.
fn assert_timeout_with_panic_diagnostic(result: &ScriptRun) {
    assert_timeout(result);
    let diagnostic = result.error.as_deref().expect("worker panic diagnostic");
    assert!(diagnostic.contains("script worker failed:"), "{result:?}");
    assert!(
        diagnostic.contains("command cleanup panicked at deadline"),
        "{result:?}"
    );
    assert_eq!(result.stderr.trim_end(), diagnostic);
    assert_ne!(result.error, result.limit_hit);
}

fn panicking_cleanup_request(started: &Arc<Semaphore>) -> crate::ScriptRequest<'static> {
    crate::ScriptRequest {
        env: Default::default(),
        script: "panic_during_cleanup",
        python_functions: None,
        limits: paused_clock_limits(),
        commands: vec![Arc::new(PanicDuringCleanup(started.clone()))],
        fs_mounts: vec![],
        cancel: CancellationToken::new(),
    }
}

#[tokio::test]
async fn timeout_preserves_worker_panic_diagnostic() {
    tokio::time::pause();
    let started = Arc::new(Semaphore::new(0));
    let request = panicking_cleanup_request(&started);
    let task = tokio::spawn(async move { BashKitBackend.run(request).await });
    started.acquire().await.unwrap().forget();
    pass_run_deadline().await;
    // With RUST_BACKTRACE set, the panic resolves a debug build's symbols
    // before the worker ends, which takes seconds on a busy machine.
    let result = tokio::time::timeout(CI_SAFE_TIMEOUT, task)
        .await
        .expect("panicking worker must be joined after timeout")
        .unwrap();
    assert_timeout_with_panic_diagnostic(&result);
}

#[tokio::test]
async fn timeout_is_reported_when_the_worker_panics_before_the_parent_sees_the_deadline() {
    tokio::time::pause();
    let started = Arc::new(Semaphore::new(0));
    let mut run = Box::pin(BashKitBackend.run(panicking_cleanup_request(&started)));
    assert!(
        std::future::poll_fn(|cx| std::task::Poll::Ready(run.as_mut().poll(cx)))
            .await
            .is_pending()
    );
    started.acquire().await.unwrap().forget();
    pass_run_deadline().await;
    // BashKit times the run out by itself. Leave the parent unpolled until the
    // worker has gone, so the parent never gets to stop the run.
    wait_for_idle_workers().await;
    let result = tokio::time::timeout(CI_SAFE_TIMEOUT, run)
        .await
        .expect("panicking worker must be joined after timeout");
    assert_timeout_with_panic_diagnostic(&result);
}

/// Waits until every worker has returned its admission permit, which it does
/// when it leaves its blocking closure.
async fn wait_for_idle_workers() {
    use crate::bashkit_backend::worker::{ADMISSION, MAX_SCRIPT_WORKERS};
    while ADMISSION[0].available_permits() != MAX_SCRIPT_WORKERS {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn completed_run_is_not_reclassified_when_parent_resumes_after_deadline() {
    tokio::time::pause();
    let mut run = Box::pin(BashKitBackend.run(crate::ScriptRequest {
        env: Default::default(),
        script: "echo completed",
        python_functions: None,
        limits: paused_clock_limits(),
        commands: vec![],
        fs_mounts: vec![],
        cancel: CancellationToken::new(),
    }));
    assert!(
        std::future::poll_fn(|cx| std::task::Poll::Ready(run.as_mut().poll(cx)))
            .await
            .is_pending()
    );
    // Don't poll the parent while the interpreter completes. Returning its
    // admission permit proves it has left the blocking closure, without sleeps.
    wait_for_idle_workers().await;
    pass_run_deadline().await;
    let result = run.await;
    assert_eq!(result.status, ScriptStatus::Ok, "{result:?}");
    assert_eq!(result.stdout, "completed\n");
    assert_eq!(result.exit_code, 0);
    assert!(result.limit_hit.is_none());
    assert!(result.error.is_none());
}

#[tokio::test]
async fn admission_wait_observes_cancel_and_deadline_without_starting_script() {
    use crate::bashkit_backend::worker::{ADMISSION, MAX_SCRIPT_WORKERS};
    let _all = ADMISSION[0]
        .clone()
        .acquire_many_owned(MAX_SCRIPT_WORKERS as u32)
        .await
        .unwrap();
    for timed_out in [false, true] {
        let token = CancellationToken::new();
        let mut run = Box::pin(BashKitBackend.run(crate::ScriptRequest {
            env: Default::default(),
            script: "echo must-not-start",
            python_functions: None,
            limits: ScriptLimits {
                timeout_secs: 1,
                ..Default::default()
            },
            commands: vec![],
            fs_mounts: vec![],
            cancel: token.clone(),
        }));
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(run.as_mut().poll(cx)))
                .await
                .is_pending()
        );
        if !timed_out {
            token.cancel();
        }
        let result = tokio::time::timeout(CI_SAFE_TIMEOUT, run).await.unwrap();
        assert!(result.stdout.is_empty());
        if timed_out {
            assert_timeout(&result);
            assert_eq!(
                result.error.as_deref(),
                Some("execution timeout exceeded (1s)")
            );
        } else {
            assert_eq!(result.status, ScriptStatus::Cancelled);
        }
        assert_eq!(ADMISSION[0].available_permits(), 0);
    }
}

#[test]
fn cancelled_queued_closures_retain_admission_until_blocking_pool_drains() {
    use crate::bashkit_backend::worker::{ADMISSION, MAX_SCRIPT_WORKERS};
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let (release, blocker) = block_worker_pool(&runtime);
    runtime.block_on(async {
        for remaining in (0..MAX_SCRIPT_WORKERS).rev() {
            let token = CancellationToken::new();
            let mut run = Box::pin(BashKitBackend.run(crate::ScriptRequest {
                env: Default::default(),
                script: "echo must-not-start",
                python_functions: None,
                limits: ScriptLimits::default(),
                commands: vec![],
                fs_mounts: vec![],
                cancel: token.clone(),
            }));
            assert!(
                std::future::poll_fn(|cx| std::task::Poll::Ready(run.as_mut().poll(cx)))
                    .await
                    .is_pending()
            );
            token.cancel();
            assert_eq!(run.await.status, ScriptStatus::Cancelled);
            assert_eq!(ADMISSION[0].available_permits(), remaining);
        }
    });
    drop(release);
    runtime.block_on(blocker).unwrap();
    runtime.block_on(async {
        tokio::time::timeout(CI_SAFE_TIMEOUT, async {
            while ADMISSION[0].available_permits() != MAX_SCRIPT_WORKERS {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    });
}
