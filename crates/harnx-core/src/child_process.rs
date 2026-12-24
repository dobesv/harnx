//! Stable OS-thread parent for worker-managed child processes.
//!
//! Linux ties `PR_SET_PDEATHSIG` to the thread that calls `fork`, not merely
//! to that thread's process. Spawning directly from a Tokio worker is unsafe:
//! `block_in_place` can hand that worker to the blocking pool, whose idle
//! threads retire and make healthy children believe their parent died. This
//! manager serializes process creation through one ordinary thread that lives
//! for as long as its owning manager.
//!
//! On Windows the same thread holds a job object that kills the children when
//! the manager or its process goes away.

#[cfg(windows)]
mod job;

use std::io;
use std::sync::{mpsc, Arc, OnceLock};
use std::thread::JoinHandle;
use tokio::process::{Child, Command};
use tokio::sync::oneshot;

#[derive(Clone)]
pub struct ChildProcessManager {
    inner: Arc<ManagerInner>,
}

struct ManagerInner {
    started: OnceLock<StartedManager>,
}

struct StartedManager {
    sender: Option<mpsc::Sender<ManagerRequest>>,
    thread: Option<JoinHandle<()>>,
    startup_error: Option<String>,
}

enum ManagerRequest {
    Spawn {
        command: Box<Command>,
        runtime: tokio::runtime::Handle,
        response: oneshot::Sender<io::Result<Child>>,
    },
    SpawnStd {
        command: Box<std::process::Command>,
        response: mpsc::SyncSender<io::Result<std::process::Child>>,
    },
    Shutdown,
}

impl std::fmt::Debug for ChildProcessManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChildProcessManager")
            .field("started", &self.inner.started.get().is_some())
            .finish()
    }
}

impl Default for ChildProcessManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ChildProcessManager {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(ManagerInner {
                started: OnceLock::new(),
            }),
        }
    }

    /// Spawn `command` from the manager's stable OS thread and return a Tokio
    /// child handle that callers may monitor from any runtime task.
    pub async fn spawn(&self, mut command: Command) -> io::Result<Child> {
        configure_managed_process(&mut command);
        let runtime = tokio::runtime::Handle::try_current().map_err(|error| {
            io::Error::other(format!(
                "spawn managed child outside a Tokio runtime: {error}"
            ))
        })?;
        let (response, result) = oneshot::channel();
        self.sender()?
            .send(ManagerRequest::Spawn {
                command: Box::new(command),
                runtime,
                response,
            })
            .map_err(|_| io::Error::other("child process manager stopped unexpectedly"))?;
        result
            .await
            .map_err(|_| io::Error::other("child process manager stopped during spawn"))?
    }

    /// Spawn a synchronous child from the stable parent thread. Use this when
    /// a drop guard must reap the child synchronously before releasing a resource.
    pub fn spawn_std(&self, mut command: std::process::Command) -> io::Result<std::process::Child> {
        configure_std_process(&mut command);
        let (response, result) = mpsc::sync_channel(1);
        self.sender()?
            .send(ManagerRequest::SpawnStd {
                command: Box::new(command),
                response,
            })
            .map_err(|_| io::Error::other("child process manager stopped unexpectedly"))?;
        result
            .recv()
            .map_err(|_| io::Error::other("child process manager stopped during spawn"))?
    }

    fn sender(&self) -> io::Result<&mpsc::Sender<ManagerRequest>> {
        let manager = self.inner.started.get_or_init(start_manager);
        manager.sender.as_ref().ok_or_else(|| {
            io::Error::other(format!(
                "child process manager failed to start: {}",
                manager.startup_error.as_deref().unwrap_or("unknown error")
            ))
        })
    }

    /// Stop the Unix process group created by this manager, including descendants.
    ///
    /// Call only for a child spawned by this manager, before polling or reaping it:
    /// the unreaped leader reserves its group ID even after it exits. Callers must
    /// still stop/reap the direct child. This is a no-op on non-Unix platforms.
    pub fn stop_process_group(&self, child: &Child) -> io::Result<()> {
        #[cfg(unix)]
        if let Some(pid) = child.id() {
            // SAFETY: managed spawn sets PGID=PID; the unreaped child reserves it.
            if unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) } == -1 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    return Err(error);
                }
            }
        }
        #[cfg(not(unix))]
        let _ = child;
        Ok(())
    }
}

fn start_manager() -> StartedManager {
    let (sender, receiver) = mpsc::channel();
    match std::thread::Builder::new()
        .name("harnx-process-manager".to_string())
        .spawn(move || run_manager(receiver))
    {
        Ok(thread) => StartedManager {
            sender: Some(sender),
            thread: Some(thread),
            startup_error: None,
        },
        Err(error) => StartedManager {
            sender: None,
            thread: None,
            startup_error: Some(error.to_string()),
        },
    }
}

impl Drop for StartedManager {
    fn drop(&mut self) {
        if let Some(sender) = &self.sender {
            let _ = sender.send(ManagerRequest::Shutdown);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run_manager(receiver: mpsc::Receiver<ManagerRequest>) {
    #[cfg(windows)]
    let job = job::KillOnCloseJob::new();
    while let Ok(request) = receiver.recv() {
        match request {
            ManagerRequest::Spawn {
                mut command,
                runtime,
                response,
            } => {
                // Tokio builds its async child reaper after std::process::Command
                // performs the actual spawn. Enter the caller's runtime here so
                // the returned Child remains compatible with its async monitor,
                // while the kernel still sees this stable thread as the parent.
                let _guard = runtime.enter();
                let spawned = command.spawn();
                #[cfg(windows)]
                if let Ok(child) = &spawned {
                    job.adopt(child.raw_handle());
                }
                let _ = response.send(spawned);
            }
            ManagerRequest::SpawnStd {
                mut command,
                response,
            } => {
                // The synchronous caller has no cancellation point between
                // sending the request and receiving the child.
                let spawned = command.spawn();
                #[cfg(windows)]
                if let Ok(child) = &spawned {
                    use std::os::windows::io::AsRawHandle;
                    job.adopt(Some(child.as_raw_handle()));
                }
                let _ = response.send(spawned);
            }
            ManagerRequest::Shutdown => break,
        }
    }
}

fn configure_managed_process(command: &mut Command) {
    configure_std_process(command.as_std_mut());
}

#[cfg(unix)]
fn configure_std_process(command: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;

    #[cfg(target_os = "linux")]
    let parent_pid = std::process::id() as libc::pid_t;
    // SAFETY: pre_exec invokes only async-signal-safe libc calls.
    unsafe {
        command.pre_exec(move || {
            if libc::setpgid(0, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            #[cfg(target_os = "linux")]
            {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == -1 {
                    return Err(io::Error::last_os_error());
                }
                if libc::getppid() != parent_pid {
                    libc::raise(libc::SIGTERM);
                }
            }
            Ok(())
        });
    }
}

#[cfg(not(unix))]
fn configure_std_process(_command: &mut std::process::Command) {}

#[cfg(test)]
#[cfg(any(target_os = "linux", windows))]
mod tests {
    use super::*;
    use std::process::Stdio;
    use std::time::Duration;

    /// Runs for about 30 seconds.
    fn long_running_command() -> Command {
        #[cfg(windows)]
        let mut command = Command::new("ping");
        #[cfg(windows)]
        command.args(["-n", "31", "127.0.0.1"]);
        #[cfg(not(windows))]
        let mut command = Command::new("sleep");
        #[cfg(not(windows))]
        command.arg("30");
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        command
    }

    #[test]
    fn managed_child_survives_tokio_blocking_thread_retirement() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_keep_alive(Duration::from_millis(25))
            .enable_all()
            .build()
            .expect("build test runtime");
        runtime.block_on(async {
            let manager = ChildProcessManager::new();
            let mut child = manager
                .spawn(long_running_command())
                .await
                .expect("spawn managed child");

            tokio::task::block_in_place(|| std::thread::sleep(Duration::from_millis(200)));
            tokio::time::sleep(Duration::from_millis(200)).await;

            assert_eq!(
                child.try_wait().expect("poll managed child"),
                None,
                "retiring a Tokio blocking thread must not terminate its managed child"
            );
            child.start_kill().expect("kill managed child");
            child.wait().await.expect("reap managed child");
        });
    }

    #[test]
    fn dropping_manager_terminates_its_children() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build test runtime");
        runtime.block_on(async {
            let manager = ChildProcessManager::new();
            assert!(
                manager.inner.started.get().is_none(),
                "constructing a manager must not start its thread"
            );
            let mut child = manager
                .spawn(long_running_command())
                .await
                .expect("spawn managed child");
            assert!(manager.inner.started.get().is_some());

            drop(manager);

            tokio::time::timeout(Duration::from_secs(2), child.wait())
                .await
                .expect("the kernel should terminate the child")
                .expect("reap terminated child");
        });
    }

    const HELPER_ENV: &str = "HARNX_CHILD_PROCESS_TEST_HELPER";
    const HELPER_STARTED: &str = "helper started its child";

    /// Rust never drops a `static`, so a child held by one is left to the
    /// kernel. The child inherits the helper's stdout, which reaches
    /// end-of-file only once both processes are gone.
    #[test]
    fn child_of_a_static_manager_does_not_outlive_its_process() {
        let helper = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "child_process::tests::exit_with_a_child_in_a_static_manager",
                "--ignored",
                "--nocapture",
            ])
            .env(HELPER_ENV, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start helper process");
        let (sender, output) = mpsc::channel();
        std::thread::spawn(move || sender.send(helper.wait_with_output()));

        let output = output
            .recv_timeout(Duration::from_secs(15))
            .expect("the child still holds the exited helper's stdout")
            .expect("collect helper output");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "helper failed: {stdout}");
        assert!(stdout.contains(HELPER_STARTED), "{stdout}");
    }

    #[test]
    #[ignore = "helper process for child_of_a_static_manager_does_not_outlive_its_process"]
    fn exit_with_a_child_in_a_static_manager() {
        static HELD: OnceLock<(ChildProcessManager, std::process::Child)> = OnceLock::new();
        if std::env::var_os(HELPER_ENV).is_none() {
            return;
        }
        let mut command = long_running_command();
        command.stdout(Stdio::inherit());
        let manager = ChildProcessManager::new();
        let child = manager
            .spawn_std(command.into_std())
            .expect("spawn managed child");
        HELD.set((manager, child)).expect("hold the child");
        println!("{HELPER_STARTED}");
    }
}
