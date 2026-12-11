// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    login_required,
    secrets::{constant_eq, digest, opaque, pkce_challenge, random_secret},
    session::{BrowserSession, SessionStatus},
    Auth,
};
use crate::error::Result;
use axum::http::HeaderMap;
use chrono::{DateTime, Utc};
use harnx_credentials::Secret;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
struct BrowserFlow {
    binding_hash: String,
    verifier: Secret<String>,
    return_to: String,
    expires: DateTime<Utc>,
    consumed: bool,
}
pub(super) struct StartedFlow {
    pub binding: String,
    pub url: String,
}
pub(super) struct CompletedFlow {
    pub session_token: String,
    pub return_to: String,
}
impl Auth {
    pub(super) async fn start_flow(&self, return_to: Option<&str>) -> Result<StartedFlow> {
        let return_to = self.safe_return(return_to)?;
        let state = random_secret()?;
        let binding = random_secret()?;
        let verifier = random_secret()?;
        let flow = BrowserFlow {
            binding_hash: digest(&binding),
            verifier: Secret::new(verifier.clone()),
            return_to,
            expires: Utc::now()
                + chrono::Duration::from_std(self.policy.flow_ttl)
                    .map_err(|_| super::unavailable())?,
            consumed: false,
        };
        self.storage
            .flows
            .write(&self.record_key("flow", &state), &flow, 0)
            .await?;
        let url = self
            .oauth
            .authorize_url(&state, &pkce_challenge(&verifier))
            .into();
        Ok(StartedFlow { binding, url })
    }
    // qual:allow(iosp) — cookie/expiry checks must precede single-use CAS, which must precede the external code exchange.
    pub(super) async fn finish_flow(
        &self,
        headers: &HeaderMap,
        state: &str,
        code: Option<&str>,
        denied: bool,
    ) -> Result<CompletedFlow> {
        if !opaque(state) {
            return Err(login_required());
        }
        let binding = Self::cookie_value(headers, &self.flow_cookie_name)?;
        let key = self.record_key("flow", state);
        let mut flow = self
            .storage
            .flows
            .read::<BrowserFlow>(&key)
            .await?
            .ok_or_else(login_required)?;
        if flow.value.consumed
            || flow.value.expires <= Utc::now()
            || !constant_eq(&digest(&binding), &flow.value.binding_hash)
        {
            return Err(login_required());
        }
        flow.value.consumed = true;
        self.storage
            .flows
            .write(&key, &flow.value, flow.revision)
            .await?;
        if denied {
            return Err(login_required());
        }
        let code = code
            .filter(|c| {
                !c.is_empty()
                    && c.len() <= super::config::OAUTH_CODE_BYTES
                    && !c.bytes().any(|b| b.is_ascii_control())
            })
            .ok_or_else(login_required)?;
        self.create_browser_session(headers, code, flow.value).await
    }
    async fn create_browser_session(
        &self,
        headers: &HeaderMap,
        code: &str,
        flow: BrowserFlow,
    ) -> Result<CompletedFlow> {
        let expires = Utc::now()
            + chrono::Duration::from_std(self.policy.session_ttl)
                .map_err(|_| super::unavailable())?;
        let tokens = self
            .oauth
            .exchange(code, flow.verifier.expose(), expires)
            .await?;
        let token = crate::github::Secret::new(tokens.access.expose().clone())?;
        let actor = self.github.browser_user(&token).await?;
        let session_token = random_secret()?;
        let session = BrowserSession {
            actor,
            csrf: Secret::new(random_secret()?),
            expires,
            status: SessionStatus::Active { tokens },
        };
        // Rotate the opaque browser session on every login; an old session cannot survive
        // account switching, and an in-flight refresh is fenced by its CAS revision.
        if let Ok(key) = self.session_key(headers) {
            self.revoke(&key).await?;
        }
        self.storage
            .sessions
            .write(&self.record_key("session", &session_token), &session, 0)
            .await?;
        Ok(CompletedFlow {
            session_token,
            return_to: flow.return_to,
        })
    }
}
