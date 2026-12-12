// SPDX-License-Identifier: MIT OR Apache-2.0

use super::Github;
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
    App {
        app_id: String,
        installation_id: u64,
        private_key_file: PathBuf,
    },
}

pub(super) struct CachedToken {
    pub(super) value: Secret,
    pub(super) expires: DateTime<Utc>,
}

impl Github {
    pub async fn credential(&self) -> Result<Secret> {
        match &self.backend {
            Backend::PatFile(path) => {
                let bytes = tokio::fs::read(path).await.map_err(|_| Error::upstream())?;
                if bytes.len() > policy::CREDENTIAL_BYTES {
                    return Err(Error::upstream());
                }
                Secret::new(String::from_utf8(bytes).map_err(|_| Error::upstream())?)
                    .map_err(|_| Error::upstream())
            }
            Backend::App {
                app_id,
                installation_id,
                private_key_file,
            } => {
                let mut cached = self.installation.lock().await;
                if let Some(token) = &*cached {
                    if token.expires
                        > Utc::now() + chrono::Duration::seconds(policy::APP_TOKEN_SKEW_SECONDS)
                    {
                        return Ok(token.value.clone());
                    }
                }
                let token = self
                    .mint_installation_token(app_id, *installation_id, private_key_file)
                    .await?;
                let value = token.value.clone();
                *cached = Some(token);
                Ok(value)
            }
        }
    }

    async fn mint_installation_token(
        &self,
        app_id: &str,
        installation_id: u64,
        private_key_file: &std::path::Path,
    ) -> Result<CachedToken> {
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
        let jwt = encode(
            &Header::new(Algorithm::RS256),
            &Claims {
                iat: now - policy::APP_TOKEN_SKEW_SECONDS,
                exp: now + policy::APP_JWT_SECONDS,
                iss: app_id,
            },
            &key,
        )
        .map_err(|_| Error::upstream())?;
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
        let (status, bytes) = self.send(Method::POST, url, &jwt, None).await?;
        if status != StatusCode::CREATED {
            return Err(Error::upstream());
        }
        let token: Token = serde_json::from_slice(&bytes).map_err(|_| Error::upstream())?;
        if token.expires_at
            <= Utc::now() + chrono::Duration::seconds(policy::APP_TOKEN_SKEW_SECONDS)
        {
            return Err(Error::upstream());
        }
        let value = Secret::new(token.token).map_err(|_| Error::upstream())?;
        Ok(CachedToken {
            value,
            expires: token.expires_at,
        })
    }

    pub async fn invalidate_credential(&self) {
        *self.installation.lock().await = None;
    }
}

impl Github {
    /// A supplied token never falls back to the backend. A backend 401 retries the
    /// entire operation once so a two-request object proof can't span credentials.
    pub(super) async fn with_credential<T, F: Future<Output = Result<T>>>(
        &self,
        supplied: Option<&Secret>,
        operation: impl Fn(Secret) -> F,
    ) -> Result<T> {
        if let Some(token) = supplied {
            return operation(token.clone()).await;
        }
        match operation(self.credential().await?).await {
            Err(Error {
                status: StatusCode::UNAUTHORIZED,
                ..
            }) => self.invalidate_credential().await,
            result => return result,
        }
        match operation(self.credential().await?).await {
            Err(Error {
                status: StatusCode::UNAUTHORIZED,
                ..
            }) => Err(Error::forbidden()),
            result => result,
        }
    }
}
