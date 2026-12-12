// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::policy;
use std::{sync::Arc, time::Duration};

use reqwest::{Method, StatusCode};
use serde::{de::DeserializeOwned, Deserialize};
use tokio::sync::Mutex;
mod credentials;
use credentials::CachedToken;
pub use credentials::{Backend, Secret};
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
    client: reqwest::Client,
    backend: Backend,
    endpoints: Endpoints,
    installation: Mutex<Option<CachedToken>>,
}

impl Github {
    pub fn new(backend: Backend) -> anyhow::Result<Arc<Self>> {
        Self::with_endpoints(backend, Endpoints::default())
    }
    pub fn with_endpoints(backend: Backend, endpoints: Endpoints) -> anyhow::Result<Arc<Self>> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(policy::GITHUB_CONNECT_SECONDS))
            .timeout(Duration::from_secs(policy::GITHUB_REQUEST_SECONDS))
            .user_agent("harnx-review")
            .no_proxy()
            .build()?;
        Ok(Arc::new(Self {
            client,
            backend,
            endpoints,
            installation: Mutex::new(None),
        }))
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

    fn api_url(&self, segments: &[&str]) -> Url {
        let mut url = self.endpoints.api.clone();
        url.path_segments_mut()
            .expect("origin URL")
            .extend(segments);
        url
    }

    async fn get<T: DeserializeOwned>(&self, url: Url, token: Option<&Secret>) -> Result<T> {
        self.request(Method::GET, url, token, None).await
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        url: Url,
        token: Option<&Secret>,
        body: Option<&serde_json::Value>,
    ) -> Result<T> {
        let (method, url) = (&method, &url);
        self.with_credential(token, |credential| async move {
            let (status, bytes) = self
                .send(method.clone(), url.clone(), credential.expose(), body)
                .await?;
            transport::decode_response(status, url, &bytes)
        })
        .await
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
        self.with_credential(None, |credential| async move {
            let result: Compare = self.get(url.clone(), Some(&credential)).await?;
            self.verify_node(repo, result.merge_base_commit, &credential)
                .await
        })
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
        let metadata: Metadata = self
            .get(self.api_url(&["repos", &name.owner, &name.name]), user)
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
