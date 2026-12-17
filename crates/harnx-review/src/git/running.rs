// SPDX-License-Identifier: MIT OR Apache-2.0

use process_wrap::tokio::ChildWrapper;

/// A running git command. Plain commands die with their process group when dropped.
/// Supervised commands get SIGTERM instead, so the supervisor ends git's whole group and
/// exits only once it's gone; killing the supervisor itself would orphan git unbounded.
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
            Self::Wrapped(child) => child.inner_mut().wait().await,
            Self::Supervised(child) => child.wait().await,
        }
    }
    // qual:allow(srp, nms) reason: "stopping reaps the supervisor, which needs the mutable borrow"
    /// Ask the supervisor to end git's group, then reap it: on return no git it started runs.
    pub(super) async fn stop(&mut self) {
        if let Self::Supervised(child) = self {
            if let Some(pid) = child.id() {
                super::supervised::terminate(pid);
                let _ = child.wait().await;
            }
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        match self {
            Self::Wrapped(child) => {
                if child.id().is_some() {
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
