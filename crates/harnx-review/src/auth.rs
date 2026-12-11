// SPDX-License-Identifier: MIT OR Apache-2.0

//! Standalone browser OAuth and machine grants. No harnx runtime identity is accepted.

use crate::{
    error::{Error, Result},
    github::Github,
    http::AccessControl,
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
