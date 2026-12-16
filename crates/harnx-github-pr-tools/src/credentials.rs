// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which GitHub credentials the server uses, chosen once at startup.
//!
//! 1. A GitHub App when `GITHUB_APP_ID` and `GITHUB_APP_PRIVATE_KEY` (a PEM file path) are
//!    set. `GITHUB_APP_INSTALLATION_ID` is optional; without it each repository's
//!    installation is looked up.
//! 2. Otherwise a token: `GH_TOKEN`, then `GITHUB_TOKEN`, then the output of
//!    `gh auth token` (run once, only when neither variable is set).
//! 3. Otherwise none. The server still starts and its tools report that no GitHub
//!    credentials are configured.

use harnx_github::{Backend, Secret};
use std::{path::PathBuf, process::Command};

pub const ENV_APP_ID: &str = "GITHUB_APP_ID";
pub const ENV_APP_PRIVATE_KEY: &str = "GITHUB_APP_PRIVATE_KEY";
pub const ENV_APP_INSTALLATION_ID: &str = "GITHUB_APP_INSTALLATION_ID";
pub const ENV_GH_TOKEN: &str = "GH_TOKEN";
pub const ENV_GITHUB_TOKEN: &str = "GITHUB_TOKEN";

/// Where the selected credentials came from, for startup logs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialSource {
    App,
    GhToken,
    GithubToken,
    GhCli,
}

#[derive(Clone, Debug)]
pub struct SelectedBackend {
    pub backend: Backend,
    pub source: CredentialSource,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CredentialConfigError {
    #[error("GITHUB_APP_INSTALLATION_ID must be a positive integer")]
    InstallationId,
}

/// Select credentials from `env` (variable lookup; empty values count as unset) and
/// `gh_cli` (the `gh auth token` output), in the order the module documents.
pub fn select_backend(
    env: &dyn Fn(&str) -> Option<String>,
    gh_cli: &dyn Fn() -> Option<String>,
) -> Result<Option<SelectedBackend>, CredentialConfigError> {
    Ok(app_backend(env)?.or_else(|| token_backend(env, gh_cli)))
}

/// A process environment variable; empty values count as unset.
// qual:api — passed by reference as the production `Startup::env` in server.rs.
pub fn process_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

/// `gh auth token`, if `gh` is installed and logged in.
// qual:api — passed by reference as the production `Startup::gh_cli` in server.rs.
pub fn gh_auth_token() -> Option<String> {
    let output = Command::new("gh").args(["auth", "token"]).output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn app_backend(
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<SelectedBackend>, CredentialConfigError> {
    let (Some(app_id), Some(key)) = (env(ENV_APP_ID), env(ENV_APP_PRIVATE_KEY)) else {
        return Ok(None);
    };
    let installation_id = match env(ENV_APP_INSTALLATION_ID) {
        None => None,
        Some(raw) => Some(
            raw.trim()
                .parse::<u64>()
                .ok()
                .filter(|id| *id > 0)
                .ok_or(CredentialConfigError::InstallationId)?,
        ),
    };
    Ok(Some(SelectedBackend {
        backend: Backend::App {
            app_id: app_id.trim().to_owned(),
            installation_id,
            private_key_file: PathBuf::from(key.trim()),
        },
        source: CredentialSource::App,
    }))
}

fn token_backend(
    env: &dyn Fn(&str) -> Option<String>,
    gh_cli: &dyn Fn() -> Option<String>,
) -> Option<SelectedBackend> {
    [
        (ENV_GH_TOKEN, CredentialSource::GhToken),
        (ENV_GITHUB_TOKEN, CredentialSource::GithubToken),
    ]
    .into_iter()
    .find_map(|(name, source)| token_from(env(name), source))
    .or_else(|| token_from(gh_cli(), CredentialSource::GhCli))
}

fn token_from(value: Option<String>, source: CredentialSource) -> Option<SelectedBackend> {
    let secret = Secret::new(value?).ok()?;
    Some(SelectedBackend {
        backend: Backend::Pat(Some(secret)),
        source,
    })
}

#[cfg(test)]
mod tests;
