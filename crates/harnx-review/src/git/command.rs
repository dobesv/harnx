// SPDX-License-Identifier: MIT OR Apache-2.0

use super::Git;
use crate::github::Secret;
use std::path::Path;
use std::process::Stdio;
use tokio::process::Command;

impl Git {
    pub(super) fn command(
        &self,
        repo: Option<&Path>,
        args: &[&str],
        token: Option<&Secret>,
    ) -> Command {
        let mut command = Command::new("git");
        self.isolate_git_environment(&mut command, args, token);
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        for setting in [
            "credential.helper=",
            "credential.useHttpPath=true",
            "http.extraHeader=",
            "http.followRedirects=false",
            "http.sslVerify=true",
            "core.fsmonitor=false",
            "core.untrackedCache=false",
            "core.sshCommand=false",
            "protocol.allow=never",
            "protocol.https.allow=always",
            "protocol.http.allow=never",
            "submodule.recurse=false",
            "fetch.recurseSubmodules=false",
            "fetch.fsckObjects=true",
            "transfer.fsckObjects=true",
            "gc.auto=0",
            "maintenance.auto=false",
            "pack.threads=1",
            "pack.windowMemory=32m",
            "core.deltaBaseCacheLimit=32m",
        ] {
            command.arg("-c").arg(setting);
        }
        if self.allow_fixture_http {
            command.arg("-c").arg("protocol.http.allow=always");
        }
        command.arg("-c").arg(format!("core.attributesFile={null}"));
        command.arg("-c").arg(format!("core.hooksPath={null}"));
        command.arg("-c").arg(format!(
            "core.bigFileThreshold={}",
            self.limits.max_file_bytes
        ));
        if let Some(repo) = repo {
            command.arg("-C").arg(repo);
        }
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }
    fn isolate_git_environment(
        &self,
        command: &mut Command,
        args: &[&str],
        token: Option<&Secret>,
    ) {
        command.env_clear();
        for key in ["PATH", "SystemRoot", "WINDIR", "TMP", "TEMP", "TMPDIR"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        command
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", null)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ASKPASS", &self.askpass)
            .env("SSH_ASKPASS", &self.askpass)
            .env("HARNX_REVIEW_ASKPASS", "1")
            .env("LC_ALL", "C");
        if let Some(token) = token {
            command.env("HARNX_REVIEW_GIT_TOKEN", token.expose());
            if let Some(remote) = args.iter().find(|arg| {
                arg.starts_with("https://") || self.allow_fixture_http && arg.starts_with("http://")
            }) {
                command.env("HARNX_REVIEW_GIT_REMOTE", remote);
            }
        }
    }
}

pub(super) fn spawn_git(
    command: Command,
) -> crate::error::Result<Box<dyn process_wrap::tokio::ChildWrapper>> {
    use process_wrap::tokio::CommandWrap;
    let mut wrapped = CommandWrap::from(command);
    #[cfg(unix)]
    wrapped.wrap(process_wrap::tokio::ProcessGroup::leader());
    #[cfg(windows)]
    wrapped
        .wrap(process_wrap::tokio::KillOnDrop)
        .wrap(process_wrap::tokio::JobObject);
    wrapped.spawn().map_err(|_| crate::error::Error::internal())
}
