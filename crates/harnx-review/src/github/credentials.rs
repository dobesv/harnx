// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    installations::{Credential, RepoContext},
    transport, Github,
};
use crate::error::{Error, Result};
use crate::policy;
use chrono::{DateTime, Utc};
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde::Serialize;
use std::{future::Future, path::PathBuf};

#[derive(Clone)]
pub struct Secret(String);
impl Secret {
    pub fn new(value: String) -> Result<Self> {
        let value = value.trim().to_owned();
        if value.is_empty()
            || value.len() > policy::CREDENTIAL_BYTES
            || value.bytes().any(|c| c.is_ascii_control() || c == b' ')
        {
            return Err(Error::invalid("invalid credential material"));
        }
        Ok(Self(value))
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}
impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[derive(Clone, Debug)]
pub enum Backend {
    PatFile(PathBuf),
    /// A token read once at startup (local mode). `None` means the file was missing or invalid,
    /// so every backend request fails until the process restarts with a usable token.
    Pat(Option<Secret>),
    App {
        app_id: String,
        /// `None` looks up each repository's installation with the App JWT.
        installation_id: Option<u64>,
        private_key_file: PathBuf,
    },
}

/// Reads a personal access token file; every failure maps to the same upstream error.
pub async fn read_token_file(path: &std::path::Path) -> Result<Secret> {
    let bytes = tokio::fs::read(path).await.map_err(|_| Error::upstream())?;
    if bytes.len() > policy::CREDENTIAL_BYTES {
        return Err(Error::upstream());
    }
    Secret::new(String::from_utf8(bytes).map_err(|_| Error::upstream())?)
        .map_err(|_| Error::upstream())
}

pub(super) struct CachedToken {
    pub(super) value: Secret,
    pub(super) expires: DateTime<Utc>,
}

pub(super) async fn app_jwt(app_id: &str, private_key_file: &std::path::Path) -> Result<String> {
    #[derive(Serialize)]
    struct Claims<'a> {
        iat: i64,
        exp: i64,
        iss: &'a str,
    }
    let key = tokio::fs::read(private_key_file)
        .await
        .map_err(|_| Error::upstream())?;
    if key.len() > policy::APP_KEY_BYTES {
        return Err(Error::upstream());
    }
    let key = EncodingKey::from_rsa_pem(&key).map_err(|_| Error::upstream())?;
    let now = Utc::now().timestamp();
    encode(
        &Header::new(Algorithm::RS256),
        &Claims {
            iat: now - policy::APP_TOKEN_SKEW_SECONDS,
            exp: now + policy::APP_JWT_SECONDS,
            iss: app_id,
        },
        &key,
    )
    .map_err(|_| Error::upstream())
}

impl Github {
    /// Backend credential for `repo`. The PAT backend and a configured installation id
    /// ignore `repo`; otherwise the repository's own installation is used.
    pub async fn credential(&self, repo: RepoContext<'_>) -> Result<Secret> {
        Ok(self.scoped_credential(repo).await?.secret().clone())
    }

    pub(crate) async fn scoped_credential(&self, repo: RepoContext<'_>) -> Result<Credential> {
        match &self.backend {
            Backend::PatFile(path) => read_token_file(path).await.map(Credential::plain),
            Backend::Pat(secret) => secret
                .clone()
                .map(Credential::plain)
                .ok_or_else(Error::upstream),
            Backend::App {
                app_id,
                installation_id: Some(installation_id),
                private_key_file,
            } => {
                let token = self
                    .installation_token(app_id, *installation_id, private_key_file)
                    .await?
                    .ok_or_else(Error::upstream)?;
                Ok(Credential::fixed(token, *installation_id))
            }
            Backend::App {
                app_id,
                installation_id: None,
                private_key_file,
            } => {
                self.resolved_credential(app_id, private_key_file, repo)
                    .await
            }
        }
    }

    /// A cached binding can name an installation that has since been deleted (uninstall
    /// and reinstall gives a new id): forget it and look the repository up once more.
    /// Bounded even if another task re-binds the repository in between.
    async fn resolved_credential(
        &self,
        app_id: &str,
        private_key_file: &std::path::Path,
        repo: RepoContext<'_>,
    ) -> Result<Credential> {
        for attempt in 0..2 {
            let (installation, cached) = self
                .resolve_installation(app_id, private_key_file, repo)
                .await?;
            match self
                .installation_token(app_id, installation, private_key_file)
                .await?
            {
                Some(token) => return Ok(Credential::resolved(token, installation, cached)),
                None if cached && attempt == 0 => self.installations.forget(repo, installation),
                None => return Err(Error::upstream()),
            }
        }
        Err(Error::upstream())
    }

    /// Per-installation cache. The slot lock is held while minting, so concurrent callers
    /// for one installation share a single token request. `None` means GitHub no longer
    /// knows the installation.
    async fn installation_token(
        &self,
        app_id: &str,
        installation_id: u64,
        private_key_file: &std::path::Path,
    ) -> Result<Option<Secret>> {
        let slot = self.installation_tokens.slot(installation_id);
        let mut cached = slot.lock().await;
        if let Some(token) = &*cached {
            if token.expires
                > Utc::now() + chrono::Duration::seconds(policy::APP_TOKEN_REFRESH_SECONDS)
            {
                return Ok(Some(token.value.clone()));
            }
        }
        let Some(token) = self
            .mint_installation_token(app_id, installation_id, private_key_file)
            .await?
        else {
            *cached = None;
            return Ok(None);
        };
        let value = token.value.clone();
        *cached = Some(token);
        Ok(Some(value))
    }

    async fn mint_installation_token(
        &self,
        app_id: &str,
        installation_id: u64,
        private_key_file: &std::path::Path,
    ) -> Result<Option<CachedToken>> {
        let jwt = app_jwt(app_id, private_key_file).await?;
        let url = self.api_url(&[
            "app",
            "installations",
            &installation_id.to_string(),
            "access_tokens",
        ]);
        #[derive(Deserialize)]
        struct Token {
            token: String,
            expires_at: DateTime<Utc>,
        }
        // `send` has already turned rate limits (429 and rate-limit 403s) into errors.
        let (status, bytes) = self.send(Method::POST, url, &jwt, None).await?;
        match status {
            StatusCode::CREATED => (),
            // Deleted or suspended installation.
            StatusCode::NOT_FOUND | StatusCode::FORBIDDEN => return Ok(None),
            _ => return Err(Error::upstream()),
        }
        let token: Token = serde_json::from_slice(&bytes).map_err(|_| Error::upstream())?;
        if token.expires_at
            <= Utc::now() + chrono::Duration::seconds(policy::APP_TOKEN_SKEW_SECONDS)
        {
            return Err(Error::upstream());
        }
        let value = Secret::new(token.token).map_err(|_| Error::upstream())?;
        Ok(Some(CachedToken {
            value,
            expires: token.expires_at,
        }))
    }

    /// Drop the cached token for `repo`'s installation, and its repository binding when
    /// the installation was looked up per repository.
    // qual:test_helper
    pub async fn invalidate_credential(&self, repo: RepoContext<'_>) {
        let installation = match &self.backend {
            Backend::PatFile(_) | Backend::Pat(_) => return,
            Backend::App {
                installation_id: Some(id),
                ..
            } => Some(*id),
            Backend::App {
                installation_id: None,
                ..
            } => {
                let installation = self.installations.lookup(repo);
                if let Some(installation) = installation {
                    self.installations.forget(repo, installation);
                }
                installation
            }
        };
        if let Some(installation) = installation {
            *self.installation_tokens.slot(installation).lock().await = None;
        }
    }

    /// Git can't tell a revoked token from a stale binding: drop both.
    pub(crate) async fn discard_credential(&self, credential: &Credential, repo: RepoContext<'_>) {
        self.evict_token(credential).await;
        if let Some(installation) = credential.resolved_installation() {
            self.installations.forget(repo, installation);
        }
    }

    /// Evict only the token that failed: another caller may already have refreshed it.
    async fn evict_token(&self, credential: &Credential) {
        let Some(installation) = credential.installation() else {
            return;
        };
        let slot = self.installation_tokens.slot(installation);
        let mut cached = slot.lock().await;
        if cached
            .as_ref()
            .is_some_and(|token| token.value.expose() == credential.secret().expose())
        {
            *cached = None;
        }
    }
}

impl Github {
    /// A supplied token never falls back to the backend. A backend 401 evicts that
    /// installation's token and retries the entire operation once, so a two-request
    /// object proof can't span credentials. A plain 404 with a cached repository →
    /// installation binding re-resolves the installation and retries once.
    pub(super) async fn with_credential<T, F: Future<Output = Result<T>>>(
        &self,
        supplied: Option<&Secret>,
        repo: RepoContext<'_>,
        operation: impl Fn(Credential) -> F,
    ) -> Result<T> {
        if let Some(token) = supplied {
            return operation(Credential::plain(token.clone())).await;
        }
        let (mut refreshed, mut re_resolved) = (false, false);
        loop {
            let credential = self.scoped_credential(repo).await?;
            let error = match operation(credential.clone()).await {
                Err(error) => error,
                result => {
                    self.confirm_credential(&credential, repo);
                    return result;
                }
            };
            if error.status == StatusCode::UNAUTHORIZED {
                if refreshed {
                    return Err(Error::forbidden());
                }
                refreshed = true;
                self.evict_token(&credential).await;
            } else if let Some(installation) = credential
                .cached_installation()
                .filter(|_| !re_resolved && transport::is_repository_not_found(&error))
            {
                re_resolved = true;
                self.installations.forget(repo, installation);
            } else {
                return Err(error);
            }
        }
    }
}
