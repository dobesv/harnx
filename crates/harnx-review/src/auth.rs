// SPDX-License-Identifier: MIT OR Apache-2.0

//! Standalone browser OAuth and machine grants. No harnx runtime identity is accepted.

use crate::{
    error::{Error, Result},
    github::Github,
    http::{AccessControl, BrowserAccess},
    model::{RepoName, Repository},
};
use async_nats::jetstream;
use async_trait::async_trait;
use axum::http::{HeaderMap, StatusCode};
use chrono::{DateTime, Utc};
use harnx_credentials::{Keyring, Secret};
use std::{sync::Arc, time::Duration};
use url::Url;

mod authorization;
mod bootstrap;
mod browser;
pub mod config;
mod flow;
pub mod machine;
mod oauth;
mod routes;
mod secrets;
mod security;
mod session;
mod storage;

use config::{AuthConfig, AuthPolicy, OAuthEndpoints, AUTH_RECHECK_SECONDS};
use machine::MachineGrant;
use oauth::OAuthClient;
use secrets::digest;
pub use session::BrowserActor;
use storage::AuthStorage;

#[derive(Default)]
pub struct AuthOptions {
    pub policy: AuthPolicy,
    pub endpoints: OAuthEndpoints,
}

pub struct Auth {
    github: Arc<Github>,
    oauth: Arc<OAuthClient>,
    storage: AuthStorage,
    public_base: Url,
    origin: String,
    audience: String,
    cookie_name: String,
    flow_cookie_name: String,
    policy: AuthPolicy,
    machines: Vec<MachineGrant>,
    requests: Arc<tokio::sync::Semaphore>,
}

/// A browser actor and repository are verified together; callers still compare expected repo id.
pub struct BrowserGrant {
    pub actor: BrowserActor,
    pub repository: Repository,
    pub expires_at: DateTime<Utc>,
    /// The backend-side authorization this request's gate already ran, if it ran one. Pass
    /// [`BrowserGrant::repo_access`] to the service so it doesn't repeat the same backend
    /// Contents probe. Local mode has no separate backend check and leaves this empty.
    pub authorized: Option<AuthorizedRepository>,
}
impl BrowserGrant {
    /// The proof when the gate produced one, otherwise only the authorized id.
    pub fn repo_access(&self) -> RepoAccess<'_> {
        match &self.authorized {
            Some(proof) => RepoAccess::Proven(proof),
            None => RepoAccess::Checked(self.repository.id),
        }
    }
}

/// Request-scoped proof that this request's auth gate ran the backend-side authorization
/// (canonical metadata plus Contents probe) for `repository` at `reference`, after the user or
/// machine side was checked. Only the auth module can construct one, it isn't serializable,
/// and nothing stores it past the request, so positive grant TTL stays zero.
#[derive(Debug)]
pub struct AuthorizedRepository {
    repository: Repository,
    reference: Option<String>,
}
impl AuthorizedRepository {
    fn new(repository: Repository, reference: Option<&str>) -> Self {
        Self {
            repository,
            reference: reference.map(str::to_owned),
        }
    }
    /// Canonical repository returned by the backend-side authorization.
    pub fn repository(&self) -> &Repository {
        &self.repository
    }
    /// The ref the backend-side Contents probe ran at, exactly as the gate received it.
    pub fn reference(&self) -> Option<&str> {
        self.reference.as_deref()
    }
    /// What this proof says about a service call for `locator` at `reference`.
    ///
    /// `Ok(Some(_))`: the proof covers the call, reuse its canonical repository. `Ok(None)`:
    /// the locator names the repository differently (GitHub compares names
    /// case-insensitively), so the caller must re-authorize that name and require the proof's
    /// id. A ref other than the one the gate probed is rejected like an id mismatch; a
    /// backend-only probe of the other ref wouldn't show the user side authorized it.
    pub(crate) fn covers(&self, locator: &RepoName, reference: &str) -> Result<Option<Repository>> {
        if self.reference() != Some(reference) {
            return Err(Error::forbidden());
        }
        let canonical = &self.repository.name;
        let same = locator.owner.eq_ignore_ascii_case(&canonical.owner)
            && locator.name.eq_ignore_ascii_case(&canonical.name);
        Ok(same.then(|| self.repository.clone()))
    }
}

/// How a service call learns that its repository was authorized in this request.
#[derive(Clone, Copy, Debug)]
pub enum RepoAccess<'a> {
    /// The gate's backend-side authorization; the service checks it matches and reuses it.
    Proven(&'a AuthorizedRepository),
    /// Only an independently authorized id; the service runs the backend-side authorization
    /// itself, exactly as it did before proofs existed.
    Checked(u64),
}
impl RepoAccess<'_> {
    /// The independently authorized immutable repository id.
    pub fn repo_id(&self) -> u64 {
        match self {
            Self::Proven(proof) => proof.repository.id,
            Self::Checked(id) => *id,
        }
    }
}

impl Auth {
    /// Share one configured NATS transport between standalone authorization and review storage.
    pub async fn storage_connection(config: &mut AuthConfig) -> anyhow::Result<async_nats::Client> {
        bootstrap::connect(config).await
    }
    pub async fn configured(
        mut config: AuthConfig,
        base: Url,
        github: Arc<Github>,
    ) -> anyhow::Result<Arc<Self>> {
        let client = Self::storage_connection(&mut config).await?;
        Self::open(
            config,
            &jetstream::new(client),
            github,
            base,
            AuthOptions::default(),
        )
        .await
    }
    pub async fn open(
        config: AuthConfig,
        js: &jetstream::Context,
        github: Arc<Github>,
        mut base: Url,
        options: AuthOptions,
    ) -> anyhow::Result<Arc<Self>> {
        config.validate()?;
        options.policy.validate()?;
        crate::config::validate_public_base(&base)?;
        base.set_path(&format!("{}/", base.path().trim_end_matches('/')));
        let secret = tokio::fs::read_to_string(&config.client_secret_file)
            .await
            .map_err(|_| anyhow::anyhow!("read review OAuth secret"))?;
        let secret = crate::github::Secret::new(secret)
            .map_err(|_| anyhow::anyhow!("invalid review OAuth secret"))?;
        let key_bytes = tokio::fs::read(&config.keyring_file)
            .await
            .map_err(|_| anyhow::anyhow!("read review keyring"))?;
        let keys = Arc::new(Keyring::from_json(&key_bytes)?);
        let audience = digest(&format!(
            "{}|{:?}|{}",
            base, config.provider, config.client_id
        ));
        let cookie_name = format!(
            "{}harnx_review_{}",
            if base.scheme() == "https" {
                "__Secure-"
            } else {
                ""
            },
            &audience[..16]
        );
        let oauth = OAuthClient::new(
            config.provider,
            config.client_id,
            Secret::new(secret.expose().to_owned()),
            base.join("auth/callback")?,
            options.endpoints,
        )?;
        let storage = AuthStorage::open(js, config.nats_replicas, keys).await?;
        Ok(Arc::new(Self {
            origin: base.origin().ascii_serialization(),
            public_base: base,
            github,
            oauth,
            storage,
            audience,
            flow_cookie_name: format!("{cookie_name}_flow"),
            cookie_name,
            policy: options.policy,
            machines: config.machines,
            requests: Arc::new(tokio::sync::Semaphore::new(crate::policy::HTTP_REQUESTS)),
        }))
    }
    /// T3 SSE must reauthorize no later than this interval, and before grant/token expiry.
    pub fn stream_recheck_interval() -> Duration {
        Duration::from_secs(AUTH_RECHECK_SECONDS)
    }
}
#[async_trait]
impl AccessControl for Auth {
    async fn browser_repository(
        &self,
        headers: &HeaderMap,
        repo: &RepoName,
        requested_ref: Option<&str>,
    ) -> Result<u64> {
        Ok(self
            .browser_repository_actor(headers, repo, requested_ref)
            .await?
            .repository
            .id)
    }
    async fn browser_access(
        &self,
        headers: &HeaderMap,
        repo: &RepoName,
        requested_ref: Option<&str>,
    ) -> Result<BrowserAccess> {
        let grant = self
            .browser_repository_actor(headers, repo, requested_ref)
            .await?;
        Ok(match grant.authorized {
            Some(proof) => BrowserAccess::Proven(proof),
            None => BrowserAccess::Checked(grant.repository.id),
        })
    }
}
pub(super) fn login_required() -> Error {
    Error::new(
        StatusCode::UNAUTHORIZED,
        "authentication_required",
        "GitHub browser authentication required",
    )
}
pub(super) fn unavailable() -> Error {
    Error::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "auth_unavailable",
        "authentication storage unavailable; retry request",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proof(reference: Option<&str>) -> AuthorizedRepository {
        AuthorizedRepository::new(
            Repository {
                id: 42,
                name: RepoName::new("New-Owner", "Renamed").unwrap(),
                default_branch: "main".into(),
            },
            reference,
        )
    }

    #[test]
    fn proof_covers_only_the_probed_ref_and_canonical_name() {
        let sha = "a".repeat(40);
        let canonical = RepoName::new("new-owner", "renamed").unwrap();
        let reused = proof(Some(&sha)).covers(&canonical, &sha).unwrap().unwrap();
        assert_eq!(reused.id, 42);
        assert_eq!(reused.name.owner, "New-Owner");
        // A different locator name needs the by-name authorization.
        let old = RepoName::new("owner", "repo").unwrap();
        assert!(proof(Some(&sha)).covers(&old, &sha).unwrap().is_none());
        // So does a name differing in only one segment.
        for other in [("new-owner", "repo"), ("owner", "renamed")] {
            let other = RepoName::new(other.0, other.1).unwrap();
            assert!(proof(Some(&sha)).covers(&other, &sha).unwrap().is_none());
        }
        // Ref mismatch and a proof without a ref are both rejected like an id mismatch.
        for proof in [proof(Some(&"b".repeat(40))), proof(None)] {
            let error = proof.covers(&canonical, &sha).unwrap_err();
            assert_eq!(error.status, StatusCode::FORBIDDEN);
            assert_eq!(error.code, "repository_access_denied");
        }
    }
}
