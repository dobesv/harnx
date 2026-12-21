// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    config::{OAuthEndpoints, OAuthProvider, AUTH_RECORD_BYTES, OAUTH_REQUEST_SECONDS},
    login_required,
};
use crate::error::{Error, Result};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use harnx_credentials::Secret;
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Duration};
use url::Url;

pub(super) struct OAuthClient {
    client: reqwest::Client,
    endpoints: OAuthEndpoints,
    provider: OAuthProvider,
    client_id: String,
    client_secret: Secret<String>,
    callback: Url,
}
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct UserTokens {
    pub access: Secret<String>,
    pub access_expires: DateTime<Utc>,
    pub refresh: Option<Secret<String>>,
    pub refresh_expires: Option<DateTime<Utc>>,
}
#[derive(Deserialize)]
struct OAuthTokenResponse {
    error: Option<String>,
    access_token: Option<String>,
    token_type: Option<String>,
    expires_in: Option<u64>,
    refresh_token: Option<String>,
    refresh_token_expires_in: Option<u64>,
}
impl OAuthClient {
    pub fn new(
        provider: OAuthProvider,
        client_id: String,
        client_secret: Secret<String>,
        callback: Url,
        endpoints: OAuthEndpoints,
    ) -> anyhow::Result<Arc<Self>> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(super::config::OAUTH_CONNECT_SECONDS))
            .timeout(Duration::from_secs(OAUTH_REQUEST_SECONDS))
            .user_agent("harnx-review")
            .build()?;
        Ok(Arc::new(Self {
            client,
            endpoints,
            provider,
            client_id,
            client_secret,
            callback,
        }))
    }
    pub fn authorize_url(&self, state: &str, challenge: &str) -> Url {
        let mut url = self.endpoints.authorize.clone();
        url.query_pairs_mut().extend_pairs([
            ("response_type", "code"),
            ("client_id", self.client_id.as_str()),
            ("redirect_uri", self.callback.as_str()),
            ("state", state),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
        ]);
        if self.provider == OAuthProvider::OAuthApp {
            url.query_pairs_mut().append_pair("scope", "repo");
        }
        url
    }
    pub async fn exchange(
        &self,
        code: &str,
        verifier: &str,
        session_expires: DateTime<Utc>,
    ) -> Result<UserTokens> {
        self.request(
            &[
                ("code", code),
                ("code_verifier", verifier),
                ("redirect_uri", self.callback.as_str()),
            ],
            session_expires,
        )
        .await
    }
    pub async fn refresh(&self, token: &str, session_expires: DateTime<Utc>) -> Result<UserTokens> {
        self.request(
            &[("grant_type", "refresh_token"), ("refresh_token", token)],
            session_expires,
        )
        .await
    }
    async fn request(
        &self,
        fields: &[(&str, &str)],
        session_expires: DateTime<Utc>,
    ) -> Result<UserTokens> {
        let mut form = vec![
            ("client_id", self.client_id.as_str()),
            ("client_secret", self.client_secret.expose().as_str()),
        ];
        form.extend_from_slice(fields);
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(&form)
            .finish();
        let response = self
            .client
            .post(self.endpoints.token.clone())
            .header("Accept", "application/json")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|_| Error::upstream())?;
        if !response.status().is_success() {
            return Err(login_required());
        }
        let mut bytes = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| Error::upstream())?;
            if bytes.len() + chunk.len() > AUTH_RECORD_BYTES {
                return Err(Error::upstream());
            }
            bytes.extend_from_slice(&chunk);
        }
        let response: OAuthTokenResponse =
            serde_json::from_slice(&bytes).map_err(|_| login_required())?;
        response.tokens(session_expires)
    }
}
impl OAuthTokenResponse {
    fn tokens(self, session_expires: DateTime<Utc>) -> Result<UserTokens> {
        if self.error.is_some()
            || !self
                .token_type
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case("bearer"))
        {
            return Err(login_required());
        }
        let access = validate_token(self.access_token.ok_or_else(login_required)?)?;
        let refresh = self.refresh_token.map(validate_token).transpose()?;
        if refresh.is_some() != self.refresh_token_expires_in.is_some() {
            return Err(login_required());
        }
        Ok(UserTokens {
            access,
            access_expires: expires(self.expires_in, session_expires)?,
            refresh,
            refresh_expires: self
                .refresh_token_expires_in
                .map(|seconds| expires(Some(seconds), session_expires))
                .transpose()?,
        })
    }
}
fn validate_token(token: String) -> Result<Secret<String>> {
    let token = crate::github::Secret::new(token).map_err(|_| login_required())?;
    Ok(Secret::new(token.expose().to_owned()))
}
fn expires(seconds: Option<u64>, maximum: DateTime<Utc>) -> Result<DateTime<Utc>> {
    let Some(seconds) = seconds else {
        return Ok(maximum);
    };
    if seconds == 0 {
        return Err(login_required());
    }
    let seconds = i64::try_from(seconds).map_err(|_| login_required())?;
    Utc::now()
        .checked_add_signed(chrono::Duration::seconds(seconds))
        .map(|time| time.min(maximum))
        .ok_or_else(login_required)
}
