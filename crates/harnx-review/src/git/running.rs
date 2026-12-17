// SPDX-License-Identifier: MIT OR Apache-2.0

use process_wrap::tokio::ChildWrapper;

/// A running git command. Plain commands die with their process group when dropped.
/// Supervised commands get SIGTERM instead, so the supervisor ends git's whole group and
/// exits only once it's gone; killing the supervisor itself would orphan git unbounded.
// Windows never constructs the Unix supervisor variant; keep its launch/ownership path unchanged.
#[cfg_attr(windows, allow(clippy::large_enum_variant))]
pub(super) enum Running {
    Wrapped(Box<dyn ChildWrapper>),
    Supervised(tokio::process::Child),
}

impl Running {
    // qual:allow(srp, nms) reason: "takes the pipe out of the child, which needs the mutable borrow"
    pub(super) fn stdout(&mut self) -> Option<tokio::process::ChildStdout> {
        match self {
            Self::Wrapped(child) => child.stdout().take(),
            Self::Supervised(child) => child.stdout.take(),
        }
    }
    // qual:allow(srp, nms) reason: "takes the pipe out of the child, which needs the mutable borrow"
    pub(super) fn stderr(&mut self) -> Option<tokio::process::ChildStderr> {
        match self {
            Self::Wrapped(child) => child.stderr().take(),
            Self::Supervised(child) => child.stderr.take(),
        }
    }
    // qual:allow(srp, nms) reason: "takes the pipe out of the child, which needs the mutable borrow"
    pub(super) fn stdin(&mut self) -> Option<tokio::process::ChildStdin> {
        match self {
            Self::Wrapped(child) => child.stdin().take(),
            Self::Supervised(child) => child.stdin.take(),
        }
    }
    // qual:allow(srp, nms) reason: "waiting reaps the child, which needs the mutable borrow"
    pub(super) async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        match self {
            Self::Wrapped(child) => {
                #[cfg(windows)]
                {
                    // Reap the leader before killing stragglers, preserving its exit status.
                    let status = child.inner_mut().wait().await?;
                    let _ = child.start_kill();
                    child.wait().await?;
                    Ok(status)
                }
                #[cfg(not(windows))]
                child.inner_mut().wait().await
            }
            Self::Supervised(child) => child.wait().await,
        }
    }
    // qual:allow(srp, nms) reason: "stopping reaps the supervisor, which needs the mutable borrow"
    /// End git's group/job and wait for its helpers before releasing cache write locks.
    pub(super) async fn stop(&mut self) {
        match self {
            Self::Supervised(child) => {
                if let Some(pid) = child.id() {
                    super::supervised::terminate(pid);
                    let _ = child.wait().await;
                }
            }
            Self::Wrapped(child) => {
                #[cfg(windows)]
                {
                    // The leader may already be reaped while helpers still hold the job open.
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                }
                #[cfg(not(windows))]
                let _ = child;
            }
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        match self {
            Self::Wrapped(child) => {
                if cfg!(windows) || child.id().is_some() {
                    let _ = child.start_kill();
                }
            }
            Self::Supervised(child) => {
                if let Some(pid) = child.id() {
                    super::supervised::terminate(pid);
                }
            }
        }
    }
}

#[cfg(test)]
#[cfg(windows)]
mod windows_tests;
