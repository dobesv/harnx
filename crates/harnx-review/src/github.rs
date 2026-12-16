// SPDX-License-Identifier: MIT OR Apache-2.0

use std::sync::Arc;

use harnx_github::{ApiBase, ClientOptions, Credential};
use reqwest::{Method, StatusCode};
use serde::{de::DeserializeOwned, Deserialize};
mod credentials;
pub use credentials::{read_token_file, Backend, RepoContext, Secret};
use url::Url;

use crate::{
    error::{Error, Result},
    model::{validate_ref, RepoName, Repository},
};

#[derive(Clone, Debug)]
pub struct Endpoints {
    api: Url,
    git: Url,
}
impl Default for Endpoints {
    fn default() -> Self {
        Self {
            api: Url::parse("https://api.github.com/").expect("fixed URL"),
            git: Url::parse("https://github.com/").expect("fixed URL"),
        }
    }
}
impl Endpoints {
    /// Local HTTP fixture only. Production CLI never accepts alternate Git hosts or remote URLs.
    // qual:test_helper — explicit loopback-only transport constructor for offline integration fixtures.
    pub fn loopback_fixture(api: Url, git: Url) -> Result<Self> {
        for url in [&api, &git] {
            if url.scheme() != "http"
                || !matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
                || url.path() != "/"
            {
                return Err(Error::invalid(
                    "fixture endpoints must be loopback HTTP origins",
                ));
            }
        }
        Ok(Self { api, git })
    }
}

pub struct Github {
    core: harnx_github::Github,
    endpoints: Endpoints,
}

impl Github {
    pub fn new(backend: Backend) -> anyhow::Result<Arc<Self>> {
        Self::with_endpoints(backend, Endpoints::default())
    }
    pub fn with_endpoints(backend: Backend, endpoints: Endpoints) -> anyhow::Result<Arc<Self>> {
        // Client defaults (redirects followed, 1 MiB body cap, no request policy) keep
        // harnx-review's GitHub traffic as it was before the client moved to harnx-github.
        let options = ClientOptions {
            api: ApiBase::new(endpoints.api.clone())?,
            user_agent: "harnx-review".into(),
            ..ClientOptions::default()
        };
        let core = harnx_github::Github::new(backend, options)?;
        Ok(Arc::new(Self { core, endpoints }))
    }

    pub(crate) fn is_fixture(&self) -> bool {
        self.endpoints.git.scheme() == "http"
    }

    pub fn remote_url(&self, repo: &RepoName) -> Result<String> {
        repo.validate()?;
        let mut url = self.endpoints.git.clone();
        url.path_segments_mut()
            .map_err(|_| Error::internal())?
            .extend([repo.owner.as_str(), &format!("{}.git", repo.name)]);
        Ok(url.into())
    }

    /// Same URL the shared client builds: both use `endpoints.api` as the API base.
    fn api_url(&self, segments: &[&str]) -> Url {
        let mut url = self.endpoints.api.clone();
        url.path_segments_mut()
            .expect("origin URL")
            .extend(segments);
        url
    }

    async fn get<T: DeserializeOwned>(
        &self,
        url: Url,
        repo: RepoContext<'_>,
        token: Option<&Credential>,
    ) -> Result<T> {
        self.request(Method::GET, url, repo, token, None).await
    }

    /// One request with exactly this token: no backend fallback or retry.
    async fn get_with<T: DeserializeOwned>(&self, url: Url, credential: &Credential) -> Result<T> {
        self.request_with(Method::GET, &url, credential, None).await
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        url: Url,
        repo: RepoContext<'_>,
        token: Option<&Credential>,
        body: Option<&serde_json::Value>,
    ) -> Result<T> {
        let (method, url) = (&method, &url);
        self.with_credential(token, repo, |credential| async move {
            self.request_with(method.clone(), url, &credential, body)
                .await
        })
        .await
    }

    async fn request_with<T: DeserializeOwned>(
        &self,
        method: Method,
        url: &Url,
        credential: &Credential,
        body: Option<&serde_json::Value>,
    ) -> Result<T> {
        let (status, bytes) = self.send(method, url.clone(), credential, body).await?;
        transport::decode_response(status, url, &bytes)
    }

    pub async fn comparison_merge_base(
        &self,
        repo: &Repository,
        base: &str,
        head: &str,
    ) -> Result<String> {
        if !crate::model::is_oid(base) || !crate::model::is_oid(head) {
            return Err(Error::invalid("merge-base lookup requires commit ids"));
        }
        #[derive(Deserialize)]
        struct Compare {
            merge_base_commit: provenance::RestCommit,
        }
        let mut url = self.api_url(&[
            "repos",
            &repo.name.owner,
            &repo.name.name,
            "compare",
            &format!("{base}...{head}"),
        ]);
        url.query_pairs_mut().append_pair("per_page", "1");
        let url = &url;
        self.with_credential(
            None,
            RepoContext::Repository(repo),
            |credential| async move {
                let result: Compare = self.get_with(url.clone(), &credential).await?;
                self.verify_node(repo, result.merge_base_commit, &credential)
                    .await
            },
        )
        .await
    }

    /// Metadata alone is not access proof. Both T2 user and backend checks use a Contents-required commit endpoint.
    pub async fn authorize(
        &self,
        name: &RepoName,
        requested_ref: Option<&str>,
    ) -> Result<Repository> {
        self.authorize_with_token(name, requested_ref, None).await
    }

    pub async fn authorize_with_token(
        &self,
        name: &RepoName,
        requested_ref: Option<&str>,
        user: Option<&Secret>,
    ) -> Result<Repository> {
        name.validate()?;
        if let Some(reference) = requested_ref {
            validate_ref(reference)?;
        }
        #[derive(Deserialize)]
        struct Metadata {
            id: u64,
            full_name: String,
            default_branch: String,
        }
        let url = &self.api_url(&["repos", &name.owner, &name.name]);
        // Name-first: the installation comes from /repos/{owner}/{repo}/installation and
        // is bound to the immutable id only after that installation's token read it.
        let supplied = credentials::supplied(user);
        let (metadata, installation) = self
            .with_credential(
                supplied.as_ref(),
                RepoContext::ByName(name),
                |credential| async move {
                    let metadata: Metadata = self.get_with(url.clone(), &credential).await?;
                    Ok((metadata, credential.resolved_installation()))
                },
            )
            .await?;
        let (owner, repo) = metadata
            .full_name
            .split_once('/')
            .ok_or_else(Error::upstream)?;
        let canonical = RepoName::new(owner, repo).map_err(|_| Error::upstream())?;
        if metadata.id == 0 || metadata.default_branch.is_empty() {
            return Err(Error::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "empty_repository",
                "repository has no reviewable published commit",
            ));
        }
        validate_ref(&metadata.default_branch).map_err(|_| Error::upstream())?;
        let repo = Repository {
            id: metadata.id,
            name: canonical,
            default_branch: metadata.default_branch,
        };
        if let Some(installation) = installation {
            // That installation's token just read this id under this canonical name.
            self.bind_installation(repo.id, &repo.name, installation);
        }
        let probe = requested_ref
            .filter(|r| *r != "WORKTREE")
            .unwrap_or(&repo.default_branch);
        match self.verified_commit(&repo, probe, user).await {
            Ok(_) => (),
            Err(error) if error.code == "ref_unavailable" && probe != repo.default_branch => {
                self.verified_commit(&repo, &repo.default_branch, user)
                    .await?;
            }
            Err(error) => return Err(error),
        }
        Ok(repo)
    }
}

mod provenance;
mod pull_requests;

mod transport;

mod browser;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_client_targets_api_github_com() {
        let github = Github::new(Backend::Pat(None)).unwrap();
        assert_eq!(
            github.core.api_base().base_url().as_str(),
            "https://api.github.com/"
        );
        assert_eq!(
            github.api_url(&["repos", "o", "r"]).as_str(),
            "https://api.github.com/repos/o/r"
        );
    }
}
