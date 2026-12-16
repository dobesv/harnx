// SPDX-License-Identifier: MIT OR Apache-2.0

//! Credentials come from `harnx-github`; this module adapts its repository context and
//! errors to harnx-review's model and HTTP errors.

use super::{transport, Github};
use crate::{
    error::{Error, Result},
    model::{RepoName, Repository},
};
pub use harnx_github::{read_token_file, Backend, Secret};
use harnx_github::{Credential, RetryableError};
use std::future::Future;

/// The repository a backend credential is for. A supplied user token, a PAT backend and
/// an App with a configured installation id ignore it.
#[derive(Clone, Copy, Debug)]
pub enum RepoContext<'a> {
    /// Name-first flows. Resolved with the documented `/repos/{owner}/{repo}/installation`.
    ByName(&'a RepoName),
    /// Immutable-id flows. Served from the binding cache, else `/repositories/{id}/installation`.
    ById(u64),
    /// A repository already verified by id and name; resolved like `ById`.
    Repository(&'a Repository),
}

impl<'a> RepoContext<'a> {
    fn core(self) -> harnx_github::RepoContext<'a> {
        match self {
            Self::ByName(name) => harnx_github::RepoContext::ByName {
                owner: &name.owner,
                name: &name.name,
            },
            Self::ById(id) => harnx_github::RepoContext::ById(id),
            Self::Repository(repo) => harnx_github::RepoContext::Repository {
                id: repo.id,
                owner: &repo.name.owner,
                name: &repo.name.name,
            },
        }
    }
}

impl From<harnx_github::Error> for Error {
    fn from(error: harnx_github::Error) -> Self {
        use harnx_github::Error as E;
        match error {
            E::Invalid(message) => Error::invalid(message),
            E::Unauthorized => transport::unauthorized(),
            E::Forbidden => Error::forbidden(),
            E::NotFound => transport::repository_not_found(),
            E::BodyTooLarge { .. } => Error::limit("GitHub response exceeds 1 MiB"),
            E::RateLimited(throttle) => Error::rate_limited(throttle.retry_after_seconds),
            E::Paused { resume_at, .. } => {
                Error::rate_limited((resume_at - chrono::Utc::now()).num_seconds().max(1) as u64)
            }
            _ => Error::upstream(),
        }
    }
}

impl RetryableError for Error {
    fn is_unauthorized(&self) -> bool {
        self.status == reqwest::StatusCode::UNAUTHORIZED
    }

    fn is_repository_not_found(&self) -> bool {
        transport::is_repository_not_found(self)
    }
}

impl Github {
    /// Backend credential for `repo`. The PAT backend and a configured installation id
    /// ignore `repo`; otherwise the repository's own installation is used.
    pub async fn credential(&self, repo: RepoContext<'_>) -> Result<Secret> {
        Ok(self.core.credential(repo.core()).await?)
    }

    pub(crate) async fn scoped_credential(&self, repo: RepoContext<'_>) -> Result<Credential> {
        Ok(self.core.scoped_credential(repo.core()).await?)
    }

    /// Drop the cached token for `repo`'s installation, and its repository binding when
    /// the installation was looked up per repository.
    // qual:test_helper
    pub async fn invalidate_credential(&self, repo: RepoContext<'_>) {
        self.core.invalidate_credential(repo.core()).await;
    }

    /// Git can't tell a revoked token from a stale binding: drop both.
    pub(crate) async fn discard_credential(&self, credential: &Credential, repo: RepoContext<'_>) {
        self.core.discard_credential(credential, repo.core()).await;
    }

    /// A repository-scoped operation succeeded with `credential`: publish the id binding
    /// for a verified repository whose installation was just looked up by id.
    pub(crate) fn confirm_credential(&self, credential: &Credential, repo: RepoContext<'_>) {
        self.core.confirm_credential(credential, repo.core());
    }

    /// That installation's token just read repository `id` under its canonical `name`.
    pub(super) fn bind_installation(&self, id: u64, name: &RepoName, installation: u64) {
        self.core
            .bind_installation(id, &name.owner, &name.name, installation);
    }

    /// A supplied token never falls back to the backend. A backend 401 evicts that
    /// installation's token and retries the entire operation once, so a two-request
    /// object proof can't span credentials. A plain 404 with a cached repository →
    /// installation binding re-resolves the installation and retries once.
    pub(super) async fn with_credential<T, F: Future<Output = Result<T>>>(
        &self,
        supplied: Option<&Credential>,
        repo: RepoContext<'_>,
        operation: impl Fn(Credential) -> F,
    ) -> Result<T> {
        self.core
            .with_credential(supplied, repo.core(), operation)
            .await
    }
}

/// A caller's own token (browser user), used without backend fallback.
pub(super) fn supplied(token: Option<&Secret>) -> Option<Credential> {
    token.map(|token| Credential::supplied(token.clone()))
}
