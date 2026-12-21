// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{Credential, RepoContext};
use crate::{
    client::Github,
    credentials::app_jwt,
    error::{Error, Result},
    policy::Bucket,
    transport::GithubRequest,
};
use reqwest::StatusCode;
use serde::Deserialize;
use std::path::Path;

// qual:allow(coupling, oi) reason: "Installation lookup and binding extends Github by concern, the way harnx-review split its client; client.rs holds the struct."
impl Github {
    /// Returns the installation for `repo` and whether it came from the cache.
    pub(crate) async fn resolve_installation(
        &self,
        app_id: &str,
        private_key_file: &Path,
        repo: RepoContext<'_>,
    ) -> Result<(u64, bool)> {
        if let Some(installation) = self.installations.lookup(repo) {
            return Ok((installation, true));
        }
        let jwt = app_jwt(app_id, private_key_file).await?;
        let installation = match repo {
            RepoContext::ByName { owner, name } => {
                let url = self.api_url(&["repos", owner, name, "installation"]);
                self.installation_lookup(url, &jwt).await?
            }
            RepoContext::ById(id) | RepoContext::Repository { id, .. } => {
                self.installation_for_repository_id(id, &jwt).await?
            }
        };
        // Only a candidate: callers bind it after its token has read and checked the repository.
        Ok((installation, false))
    }

    /// A repository-scoped operation succeeded with `credential`: publish the id binding
    /// for a verified repository whose installation was just looked up by id.
    pub fn confirm_credential(&self, credential: &Credential, repo: RepoContext<'_>) {
        if let (Some(installation), RepoContext::Repository { id, .. }) =
            (credential.fresh_installation(), repo)
        {
            self.installations.bind_id(id, installation);
        }
    }

    /// Bind repository `id` and its canonical `owner/name` to `installation`. Call only
    /// after that installation's token has read the repository and the caller checked its
    /// id and name; later requests for it then skip the lookup (and reuse the cached token).
    pub fn bind_installation(&self, id: u64, owner: &str, name: &str, installation: u64) {
        self.installations.bind(id, owner, name, installation);
    }

    /// The confirm step: bind the repository to `credential`'s looked-up installation, if
    /// it has one. A no-op for token backends, supplied tokens and a configured installation.
    pub fn confirm_installation(&self, credential: &Credential, id: u64, owner: &str, name: &str) {
        if let Some(installation) = credential.resolved_installation() {
            self.bind_installation(id, owner, name, installation);
        }
    }

    /// Id-only lookup. `GET /repositories/{id}/installation` is undocumented (go-github,
    /// octokit.net and octocrab use it); keep every use behind this function so it's
    /// easy to replace if GitHub removes it.
    async fn installation_for_repository_id(&self, id: u64, jwt: &str) -> Result<u64> {
        let url = self.api_url(&["repositories", &id.to_string(), "installation"]);
        self.installation_lookup(url, jwt).await
    }

    // qual:allow(iosp) — moved unchanged from harnx-review: decodes one lookup response.
    async fn installation_lookup(&self, url: url::Url, jwt: &str) -> Result<u64> {
        #[derive(Deserialize)]
        struct Installation {
            id: u64,
        }
        let response = self
            .send(
                Bucket::App,
                jwt,
                GithubRequest::new(reqwest::Method::GET, url),
            )
            .await?;
        match response.status {
            StatusCode::OK => {
                let found: Installation = serde_json::from_slice(&response.body)
                    .map_err(|_| Error::Upstream("malformed installation"))?;
                if found.id == 0 {
                    return Err(Error::Upstream("malformed installation"));
                }
                Ok(found.id)
            }
            // Not installed on this repository, or no such repository: same answer as
            // a metadata lookup the backend can't see.
            StatusCode::NOT_FOUND => Err(Error::NotFound),
            // An App JWT that GitHub rejects is a deployment problem, not a user's.
            _ => Err(Error::Upstream("installation lookup failed")),
        }
    }
}
