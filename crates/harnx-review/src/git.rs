// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::policy;
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use process_wrap::tokio::ChildWrapper;
use tokio::{io::AsyncReadExt, sync::Semaphore};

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

struct Running(Box<dyn ChildWrapper>);
impl Drop for Running {
    fn drop(&mut self) {
        if self.0.id().is_some() {
            let _ = self.0.start_kill();
        }
    }
}

#[derive(Debug)]
pub struct Output {
    pub success: bool,
    pub stdout: Vec<u8>,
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
            Err(Error::new(
                axum::http::StatusCode::BAD_GATEWAY,
                "git_failed",
                "Git operation failed",
            ))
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
        let _permit = tokio::time::timeout(self.limits.git_timeout, self.slots.acquire())
            .await
            .map_err(|_| Error::limit("Git concurrency queue deadline exceeded"))?
            .map_err(|_| Error::internal())?;
        let command = self.command(repo, args, token);
        self.metrics.commands.fetch_add(1, Ordering::Relaxed);
        let child = command::spawn_git(command)?;
        let mut child = Running(child);
        let stdout = child.0.stdout().take().ok_or_else(Error::internal)?;
        let stderr = child.0.stderr().take().ok_or_else(Error::internal)?;
        let max = self.limits.git_output_bytes;
        let operation = async {
            let pipes = async {
                let (stdout, _) =
                    tokio::try_join!(bounded_read(stdout, max), bounded_read(stderr, max))?;
                let status = child
                    .0
                    .inner_mut()
                    .wait()
                    .await
                    .map_err(|_| Error::internal())?;
                Ok(Output {
                    success: status.success(),
                    stdout,
                })
            };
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
        let result = tokio::time::timeout(self.limits.git_timeout, operation)
            .await
            .unwrap_or_else(|_| {
                Err(Error::new(
                    axum::http::StatusCode::GATEWAY_TIMEOUT,
                    "git_timeout",
                    "Git deadline exceeded",
                ))
            });
        if !result.as_ref().is_ok_and(|output| output.success) {
            self.metrics.failures.fetch_add(1, Ordering::Relaxed);
        }
        result
    }

    pub async fn fetch(
        &self,
        path: &Path,
        remote: &str,
        token: &Secret,
        refs: &[&str],
        disk_guard: bool,
    ) -> Result<()> {
        self.metrics.fetches.fetch_add(1, Ordering::Relaxed);
        let mut args = vec![
            "fetch",
            "--no-tags",
            "--prune",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--force",
            "--",
            remote,
        ];
        args.extend_from_slice(refs);
        self.run(Some(path), &args, Some(token), disk_guard.then_some(path))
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

async fn bounded_read(
    mut reader: impl tokio::io::AsyncRead + Unpin,
    max: usize,
) -> Result<Vec<u8>> {
    let mut result = Vec::new();
    let mut buf = [0u8; policy::IO_BUFFER_BYTES];
    loop {
        let n = reader.read(&mut buf).await.map_err(|_| Error::internal())?;
        if n == 0 {
            return Ok(result);
        }
        if result.len() + n > max {
            return Err(Error::limit("Git output limit exceeded"));
        }
        result.extend_from_slice(&buf[..n]);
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
