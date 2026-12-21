// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::policy;
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use tokio::sync::Semaphore;

use crate::{
    config::Limits,
    error::{Error, Result},
    github::Secret,
};

#[derive(Default)]
pub struct GitMetrics {
    pub commands: AtomicU64,
    pub fetches: AtomicU64,
    pub failures: AtomicU64,
}

pub struct Git {
    limits: Limits,
    askpass: PathBuf,
    allow_fixture_http: bool,
    slots: Semaphore,
    pub metrics: GitMetrics,
}

/// A write-capable git command: it runs under the supervisor with `timeout` as its deadline
/// and inherits `locks`, so they stay held until git's whole process tree is gone.
pub(crate) struct Supervision<'a> {
    pub locks: &'a [&'a std::fs::File],
    pub timeout: std::time::Duration,
}

#[derive(Debug)]
pub struct Output {
    pub success: bool,
    pub stdout: Vec<u8>,
    code: Option<i32>,
}

pub(crate) fn git_timeout() -> Error {
    Error::new(
        axum::http::StatusCode::GATEWAY_TIMEOUT,
        "git_timeout",
        "Git deadline exceeded",
    )
}
pub(crate) fn git_failed() -> Error {
    Error::new(
        axum::http::StatusCode::BAD_GATEWAY,
        "git_failed",
        "Git operation failed",
    )
}
impl Output {
    pub fn text(&self) -> Result<&str> {
        std::str::from_utf8(&self.stdout)
            .map_err(|_| Error::invalid("repository contains non-UTF-8 names"))
    }
    pub fn checked(self) -> Result<Self> {
        if self.success {
            Ok(self)
        } else {
            Err(git_failed())
        }
    }
}

impl Git {
    pub(crate) fn new(limits: Limits, askpass: PathBuf, allow_fixture_http: bool) -> Arc<Self> {
        Arc::new(Self {
            slots: Semaphore::new(limits.git_processes),
            limits,
            askpass,
            allow_fixture_http,
            metrics: GitMetrics::default(),
        })
    }

    /// Each command has clean credentials/config, a process permit, deadline and bounded pipes.
    /// No command string, repository output or credential is logged or returned in errors.
    pub async fn run(
        &self,
        repo: Option<&Path>,
        args: &[&str],
        token: Option<&Secret>,
        disk_guard: Option<&Path>,
    ) -> Result<Output> {
        self.run_with_input(repo, args, token, disk_guard, None)
            .await
    }

    pub(crate) async fn run_with_input(
        &self,
        repo: Option<&Path>,
        args: &[&str],
        token: Option<&Secret>,
        disk_guard: Option<&Path>,
        input: Option<&[u8]>,
    ) -> Result<Output> {
        self.execute(repo, args, token, disk_guard, input, None)
            .await
    }

    /// Like [`Self::run_with_input`] for a command that writes to a cached repository.
    // qual:allow(srp, max_parameters=6) reason: "run_with_input's arguments plus the supervision that holds the caller's locks"
    pub(crate) async fn run_held(
        &self,
        repo: Option<&Path>,
        args: &[&str],
        token: Option<&Secret>,
        disk_guard: Option<&Path>,
        input: Option<&[u8]>,
        held: &Supervision<'_>,
    ) -> Result<Output> {
        self.execute(repo, args, token, disk_guard, input, Some(held))
            .await
    }

    // qual:allow(srp, max_parameters=6) reason: "the one place every run variant funnels into; the variants name the options"
    async fn execute(
        &self,
        repo: Option<&Path>,
        args: &[&str],
        token: Option<&Secret>,
        disk_guard: Option<&Path>,
        input: Option<&[u8]>,
        held: Option<&Supervision<'_>>,
    ) -> Result<Output> {
        let _permit = tokio::time::timeout(self.limits.git_timeout, self.slots.acquire())
            .await
            .map_err(|_| Error::limit("Git concurrency queue deadline exceeded"))?
            .map_err(|_| Error::internal())?;
        let supervised = held.filter(|_| cfg!(unix));
        let mut command = self.command(repo, args, token, supervised.map(|held| held.timeout));
        if input.is_some() {
            command.stdin(std::process::Stdio::piped());
        }
        self.metrics.commands.fetch_add(1, Ordering::Relaxed);
        let mut child = match supervised {
            Some(held) => Running::Supervised(supervised::spawn(command, held.locks)?),
            None => Running::wrapped(command::spawn_git(command)?),
        };
        let deadline = held.map_or(self.limits.git_timeout, |held| {
            if supervised.is_some() {
                held.timeout + supervised::SERVICE_MARGIN
            } else {
                held.timeout
            }
        });
        let operation = async {
            let pipes = io::collect(&mut child, self.limits.git_output_bytes, input);
            let monitor = async {
                loop {
                    tokio::time::sleep(std::time::Duration::from_millis(policy::DISK_POLL_MILLIS))
                        .await;
                    if let Some(path) = disk_guard {
                        if directory_bytes(path, self.limits.max_repo_bytes).await?
                            > self.limits.max_repo_bytes
                        {
                            return Err(Error::limit("repository disk limit exceeded"));
                        }
                    }
                }
            };
            tokio::select! { result = pipes => result, result = monitor => result }
        };
        let mut result = tokio::time::timeout(deadline, operation)
            .await
            .unwrap_or_else(|_| Err(git_timeout()));
        if !result.as_ref().is_ok_and(|output| output.success) {
            let stopped = child.stop().await.map_err(|_| Error::internal());
            result = stopped.and(result);
        }
        if supervised.is_some()
            && result
                .as_ref()
                .is_ok_and(|output| output.code == Some(supervised::TIMED_OUT))
        {
            result = Err(git_timeout());
        }
        if !result.as_ref().is_ok_and(|output| output.success) {
            self.metrics.failures.fetch_add(1, Ordering::Relaxed);
        }
        result
    }

    // qual:allow(srp, max_parameters=6) reason: "the fetch target, credentials, refspecs and the write supervision are all independent"
    pub(crate) async fn fetch(
        &self,
        path: &Path,
        remote: &str,
        token: &Secret,
        refs: &[&str],
        disk_guard: bool,
        supervision: Option<&Supervision<'_>>,
    ) -> Result<()> {
        self.metrics.fetches.fetch_add(1, Ordering::Relaxed);
        // Never import a name from the mutable Git URL, even when it matches a
        // configured remote. Refs are published separately from ID-certified OIDs.
        if refs.is_empty() || refs.iter().any(|oid| !crate::model::is_oid(oid)) {
            return Err(Error::invalid("fetch requires exact authorized object ids"));
        }
        let args = [
            "fetch",
            "--stdin",
            "--no-tags",
            "--refmap=",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--",
            remote,
        ];
        self.execute(
            Some(path),
            &args,
            Some(token),
            disk_guard.then_some(path),
            Some(refs.join("\n").as_bytes()),
            supervision,
        )
        .await?
        .checked()?;
        Ok(())
    }

    pub async fn resolve(&self, path: &Path, reference: &str) -> Result<Option<String>> {
        let spec = format!("{reference}^{{commit}}");
        let result = self
            .run(
                Some(path),
                &["rev-parse", "--verify", "--end-of-options", &spec],
                None,
                None,
            )
            .await?;
        if !result.success {
            return Ok(None);
        }
        let oid = result.text()?.trim();
        if !crate::model::is_oid(oid) {
            return Err(Error::internal());
        }
        Ok(Some(oid.into()))
    }
}

/// Called before CLI parsing; Git passes only its prompt in argv, never credential material.
pub fn askpass() -> Option<std::process::ExitCode> {
    std::env::var_os("HARNX_REVIEW_ASKPASS")?;
    let prompt = std::env::args().nth(1).unwrap_or_default();
    if !credential_prompt_matches(&prompt) {
        return Some(std::process::ExitCode::FAILURE);
    }
    if prompt.starts_with("Username") {
        println!("x-access-token");
        Some(std::process::ExitCode::SUCCESS)
    } else if prompt.starts_with("Password") {
        match std::env::var("HARNX_REVIEW_GIT_TOKEN") {
            Ok(token) => {
                println!("{token}");
                Some(std::process::ExitCode::SUCCESS)
            }
            Err(_) => Some(std::process::ExitCode::FAILURE),
        }
    } else {
        Some(std::process::ExitCode::FAILURE)
    }
}

mod command;
mod io;
mod running;
use running::Running;
#[cfg(unix)]
mod supervise;
#[cfg(unix)]
pub use supervise::supervise;
mod supervised;

fn credential_prompt_matches(prompt: &str) -> bool {
    let Some((_, rest)) = prompt.split_once('\'') else {
        return false;
    };
    let Some((remote, _)) = rest.rsplit_once('\'') else {
        return false;
    };
    let Ok(mut remote) = url::Url::parse(remote) else {
        return false;
    };
    let Ok(expected) = std::env::var("HARNX_REVIEW_GIT_REMOTE") else {
        return false;
    };
    let Ok(expected) = url::Url::parse(&expected) else {
        return false;
    };
    if remote.password().is_some() {
        return false;
    }
    let _ = remote.set_username("");
    remote == expected
}

mod inventory;
pub use inventory::directory_bytes;
