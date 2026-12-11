// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    config::REFRESH_LEASE_SECONDS, login_required, oauth::UserTokens, storage::AuthVersion, Auth,
};
use crate::error::{Error, Result};
use axum::http::HeaderMap;
use chrono::{DateTime, Utc};
use harnx_credentials::Secret;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct BrowserActor {
    pub github_user_id: u64,
    pub login: String,
}
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct BrowserSession {
    pub actor: BrowserActor,
    pub csrf: Secret<String>,
    pub expires: DateTime<Utc>,
    pub status: SessionStatus,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum SessionStatus {
    Active { tokens: UserTokens },
    Refreshing { until: DateTime<Utc> },
    Revoked,
}
pub(super) struct SessionRead {
    pub key: String,
    pub version: AuthVersion<BrowserSession>,
}

impl Auth {
    // qual:allow(iosp) — leader reread, refresh CAS and bounded wait are one state-machine loop; no lease may be retried after ambiguity.
    pub(super) async fn session(&self, headers: &HeaderMap) -> Result<SessionRead> {
        let key = self.session_key(headers)?;
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(
                REFRESH_LEASE_SECONDS + super::config::REFRESH_WAIT_SLACK_SECONDS,
            );
        loop {
            let version = self
                .storage
                .sessions
                .read::<BrowserSession>(&key)
                .await?
                .ok_or_else(login_required)?;
            Self::validate_session(&version.value)?;
            match &version.value.status {
                SessionStatus::Active { tokens } if tokens.access_expires > Utc::now() => {
                    return Ok(SessionRead { key, version })
                }
                SessionStatus::Active { .. } => match self.refresh_session(&key, version).await {
                    Ok(()) => (),
                    Err(error) if error.code == "auth_conflict" => (),
                    Err(error) => return Err(error),
                },
                SessionStatus::Refreshing { until } if *until > Utc::now() => {
                    if tokio::time::Instant::now() >= deadline {
                        return Err(super::unavailable());
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(
                        super::config::REFRESH_POLL_MILLIS,
                    ))
                    .await;
                }
                _ => return Err(login_required()),
            }
        }
    }
    fn validate_session(session: &BrowserSession) -> Result<()> {
        if session.expires <= Utc::now()
            || session.actor.github_user_id == 0
            || matches!(session.status, SessionStatus::Revoked)
        {
            return Err(login_required());
        }
        Ok(())
    }
    async fn refresh_session(&self, key: &str, version: AuthVersion<BrowserSession>) -> Result<()> {
        let SessionStatus::Active { tokens } = &version.value.status else {
            return Err(login_required());
        };
        let refresh = tokens.refresh.as_ref().ok_or_else(login_required)?;
        if tokens
            .refresh_expires
            .is_none_or(|expiry| expiry <= Utc::now())
        {
            return Err(login_required());
        }
        let until = Utc::now() + chrono::Duration::seconds(REFRESH_LEASE_SECONDS as i64);
        let mut session = version.value.clone();
        session.status = SessionStatus::Refreshing { until };
        // Durable lease and credential version are one CAS. Never reacquire an expired
        // in-flight refresh: its provider side effect might have rotated the token.
        let revision = self
            .storage
            .sessions
            .write(key, &session, version.revision)
            .await?;
        let result = self.refresh_identity(refresh.expose(), &session).await;
        session.status = match result {
            Ok(tokens) if Utc::now() < until => SessionStatus::Active { tokens },
            _ => SessionStatus::Revoked,
        };
        let deadline = matches!(session.status, SessionStatus::Active { .. }).then_some(until);
        self.storage
            .sessions
            .write_before(key, &session, revision, deadline)
            .await?;
        if matches!(session.status, SessionStatus::Revoked) {
            return Err(login_required());
        }
        Ok(())
    }
    async fn refresh_identity(
        &self,
        refresh: &str,
        session: &BrowserSession,
    ) -> Result<UserTokens> {
        let tokens = self.oauth.refresh(refresh, session.expires).await?;
        let user_token = crate::github::Secret::new(tokens.access.expose().clone())?;
        let actor = self.github.browser_user(&user_token).await?;
        if actor.github_user_id != session.actor.github_user_id {
            return Err(login_required());
        }
        Ok(tokens)
    }
    pub(super) fn session_tokens(session: &BrowserSession) -> Result<&UserTokens> {
        match &session.status {
            SessionStatus::Active { tokens } => Ok(tokens),
            _ => Err(login_required()),
        }
    }
    pub(super) async fn revoke(&self, key: &str) -> Result<()> {
        for _ in 0..super::config::AUTH_CAS_ATTEMPTS {
            let Some(mut version) = self.storage.sessions.read::<BrowserSession>(key).await? else {
                return Ok(());
            };
            version.value.status = SessionStatus::Revoked;
            match self
                .storage
                .sessions
                .write(key, &version.value, version.revision)
                .await
            {
                Ok(_) => return Ok(()),
                Err(error) if error.code == "auth_conflict" => continue,
                Err(error) => return Err(error),
            }
        }
        Err(Error::new(
            axum::http::StatusCode::CONFLICT,
            "auth_conflict",
            "authentication changed; retry logout",
        ))
    }
}
