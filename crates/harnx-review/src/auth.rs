// SPDX-License-Identifier: MIT OR Apache-2.0

//! Browser identity for both access modes, and the OAuth mode that issues it.
//!
//! [`VerifiedBrowser`], [`BrowserActor`] and [`BrowserGrant`] are mode-neutral: the auth layer
//! in [`crate::access::AccessMode::protect`] inserts a `VerifiedBrowser` for an OAuth session
//! or, in local mode, for the GitHub token owner after the local request guard passed.
//! [`Auth`] is the OAuth side: GitHub sign-in, browser sessions in NATS KV, and per-repository
//! grants. No harnx runtime identity is accepted.

use crate::{
    error::{Error, Result},
    github::Github,
    model::{RepoName, Repository},
};
use async_nats::jetstream;
use axum::{
    extract::FromRequestParts,
    http::{request::Parts, StatusCode},
};
use chrono::{DateTime, Utc};
use harnx_credentials::{Keyring, Secret};
use std::sync::Arc;
use url::Url;

mod authorization;
mod browser;
pub mod config;
mod flow;
mod oauth;
mod routes;
mod secrets;
pub(crate) use secrets::{constant_eq, random_secret};
mod security;
mod session;
mod storage;

use config::{AuthConfig, AuthPolicy, OAuthEndpoints};
use oauth::OAuthClient;
use secrets::digest;
pub use session::BrowserActor;
use storage::AuthStorage;

pub struct AuthOptions {
    pub policy: AuthPolicy,
    pub endpoints: OAuthEndpoints,
    /// JetStream replica count for the auth buckets: `NatsEndpoint::resolved_replicas()` of the
    /// shared connection, so it follows `HARNX_NATS_REPLICAS`.
    pub replicas: usize,
}
impl Default for AuthOptions {
    fn default() -> Self {
        Self {
            policy: AuthPolicy::default(),
            endpoints: OAuthEndpoints::default(),
            replicas: 1,
        }
    }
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
}

/// A browser request whose credentials the mode's auth layer checked once before routing:
/// the OAuth session (plus origin and CSRF for mutations), or in local mode the exact host,
/// origin and CSRF token and the token owner's identity. Handlers read it from the request
/// extensions and never repeat those checks.
#[derive(Clone)]
pub struct VerifiedBrowser {
    actor: BrowserActor,
    /// The OAuth session the checks read; local mode has none.
    session: Option<Arc<session::SessionRead>>,
}
impl VerifiedBrowser {
    fn oauth(session: session::SessionRead) -> Self {
        Self {
            actor: session.version.value.actor.clone(),
            session: Some(Arc::new(session)),
        }
    }
    /// The local token owner, after the local request guard passed.
    pub(crate) fn local(actor: BrowserActor) -> Self {
        Self {
            actor,
            session: None,
        }
    }
    pub fn actor(&self) -> &BrowserActor {
        &self.actor
    }
    fn session(&self) -> Result<&session::SessionRead> {
        self.session.as_deref().ok_or_else(login_required)
    }
}
/// Routes behind the auth layer extract the verified browser it inserted. A route mounted
/// without that layer finds none and fails closed.
impl<S: Send + Sync> FromRequestParts<S> for VerifiedBrowser {
    type Rejection = Error;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self> {
        parts
            .extensions
            .get::<Self>()
            .cloned()
            .ok_or_else(login_required)
    }
}

/// A browser actor and repository are verified together; callers still compare expected repo id.
pub struct BrowserGrant {
    pub actor: BrowserActor,
    pub repository: Repository,
    pub expires_at: DateTime<Utc>,
    /// The backend-side authorization this request's gate already ran. Pass
    /// [`BrowserGrant::repo_access`] to the service so it doesn't repeat the same backend
    /// Contents probe. In local mode the backend check is the user check, so it's always set.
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
/// (canonical metadata plus Contents probe) for `repository` at `reference`, after the user
/// side was checked. Only the browser gates construct one, it isn't serializable,
/// and nothing stores it past the request, so positive grant TTL stays zero.
#[derive(Debug)]
pub struct AuthorizedRepository {
    repository: Repository,
    reference: Option<String>,
}
impl AuthorizedRepository {
    pub(crate) fn new(repository: Repository, reference: Option<&str>) -> Self {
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
        let storage = AuthStorage::open(js, options.replicas, keys).await?;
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
        }))
    }
}
pub(crate) fn login_required() -> Error {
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
