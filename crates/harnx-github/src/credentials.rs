// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::{
    client::Github,
    error::{Error, Result},
    installations::{CachedToken, Credential, RepoContext},
    limits,
    policy::Bucket,
    secret::{read_token_file, Secret},
    transport::GithubRequest,
};
use chrono::{DateTime, Utc};
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub enum Backend {
    PatFile(PathBuf),
    /// A token read once at startup. `None` means it was missing or invalid, so every
    /// backend request fails until the process restarts with a usable token.
    Pat(Option<Secret>),
    App {
        app_id: String,
        /// `None` looks up each repository's installation with the App JWT.
        installation_id: Option<u64>,
        private_key_file: PathBuf,
    },
}

pub(crate) async fn app_jwt(app_id: &str, private_key_file: &Path) -> Result<String> {
    #[derive(Serialize)]
    struct Claims<'a> {
        iat: i64,
        exp: i64,
        iss: &'a str,
    }
    let unusable = || Error::Upstream("unusable App private key");
    let key = tokio::fs::read(private_key_file)
        .await
        .map_err(|_| unusable())?;
    if key.len() > limits::APP_KEY_BYTES {
        return Err(unusable());
    }
    let key = EncodingKey::from_rsa_pem(&key).map_err(|_| unusable())?;
    let now = Utc::now().timestamp();
    encode(
        &Header::new(Algorithm::RS256),
        &Claims {
            iat: now - limits::APP_TOKEN_SKEW_SECONDS,
            exp: now + limits::APP_JWT_SECONDS,
            iss: app_id,
        },
        &key,
    )
    .map_err(|_| unusable())
}

// qual:allow(coupling, oi) reason: "Credential acquisition and caching extends Github by concern, the way harnx-review split its client; client.rs holds the struct."
impl Github {
    /// Backend token for `repo`. The PAT backend and a configured installation id
    /// ignore `repo`; otherwise the repository's own installation is used.
    pub async fn credential(&self, repo: RepoContext<'_>) -> Result<Secret> {
        Ok(self.scoped_credential(repo).await?.secret().clone())
    }

    /// Backend credential for `repo`, with the installation it came from.
    pub async fn scoped_credential(&self, repo: RepoContext<'_>) -> Result<Credential> {
        match &self.backend {
            Backend::PatFile(path) => read_token_file(path).await.map(Credential::token),
            Backend::Pat(secret) => secret
                .clone()
                .map(Credential::token)
                .ok_or(Error::Upstream("no GitHub token configured")),
            Backend::App {
                app_id,
                installation_id: Some(installation_id),
                private_key_file,
            } => {
                let token = self
                    .installation_token(app_id, *installation_id, private_key_file)
                    .await?
                    .ok_or(Error::Upstream("configured installation unavailable"))?;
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
    // qual:allow(iosp) — moved unchanged from harnx-review: the retry loop reads best inline.
    async fn resolved_credential(
        &self,
        app_id: &str,
        private_key_file: &Path,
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
                None => break,
            }
        }
        Err(Error::Upstream("installation unavailable"))
    }

    /// Per-installation cache. The slot lock is held while minting, so concurrent callers
    /// for one installation share a single token request. `None` means GitHub no longer
    /// knows the installation.
    // qual:allow(iosp) — moved unchanged from harnx-review: cache check and mint share the slot lock.
    async fn installation_token(
        &self,
        app_id: &str,
        installation_id: u64,
        private_key_file: &Path,
    ) -> Result<Option<Secret>> {
        let slot = self.installation_tokens.slot(installation_id);
        let mut cached = slot.lock().await;
        if let Some(token) = &*cached {
            if token.expires
                > Utc::now() + chrono::Duration::seconds(limits::APP_TOKEN_REFRESH_SECONDS)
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

    // qual:allow(iosp) — moved unchanged from harnx-review: status and expiry checks of one response.
    async fn mint_installation_token(
        &self,
        app_id: &str,
        installation_id: u64,
        private_key_file: &Path,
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
        let response = self
            .send(Bucket::App, &jwt, GithubRequest::new(Method::POST, url))
            .await?;
        let malformed = || Error::Upstream("malformed installation token");
        match response.status {
            StatusCode::CREATED => (),
            // Deleted or suspended installation.
            StatusCode::NOT_FOUND | StatusCode::FORBIDDEN => return Ok(None),
            _ => return Err(Error::Upstream("installation token mint failed")),
        }
        let token: Token = serde_json::from_slice(&response.body).map_err(|_| malformed())?;
        if token.expires_at
            <= Utc::now() + chrono::Duration::seconds(limits::APP_TOKEN_SKEW_SECONDS)
        {
            return Err(malformed());
        }
        let value = Secret::new(token.token).map_err(|_| malformed())?;
        Ok(Some(CachedToken {
            value,
            expires: token.expires_at,
        }))
    }

    /// Drop the cached token for `repo`'s installation, and its repository binding when
    /// the installation was looked up per repository.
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

    /// For failures that can't tell a revoked token from a stale binding (git over HTTPS):
    /// drop both.
    pub async fn discard_credential(&self, credential: &Credential, repo: RepoContext<'_>) {
        self.evict_token(credential).await;
        if let Some(installation) = credential.resolved_installation() {
            self.installations.forget(repo, installation);
        }
    }

    /// Evict only the token that failed: another caller may already have refreshed it.
    pub(crate) async fn evict_token(&self, credential: &Credential) {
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
