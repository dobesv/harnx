// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    login_required,
    session::{SessionRead, SessionStatus},
    Auth, BrowserGrant,
};
use crate::{
    error::{Error, Result},
    github::{Github, Secret},
    model::{RepoName, Repository},
};
use axum::http::{HeaderMap, StatusCode};
use chrono::Utc;

pub(super) enum RepoSelector<'a> {
    Name(&'a RepoName),
    Id(u64),
}
impl RepoSelector<'_> {
    pub async fn authorize(
        &self,
        github: &Github,
        reference: Option<&str>,
        token: Option<&Secret>,
    ) -> Result<Repository> {
        match self {
            Self::Name(name) => github.authorize_with_token(name, reference, token).await,
            Self::Id(id) => github.authorize_id_with_token(*id, reference, token).await,
        }
    }
}
impl Auth {
    /// No positive repo-grant cache: canonical identity and both Contents probes run on every read.
    pub async fn browser_repository_actor(
        &self,
        headers: &HeaderMap,
        name: &RepoName,
        reference: Option<&str>,
    ) -> Result<BrowserGrant> {
        let session = self.session(headers).await?;
        self.browser_for_session(session, RepoSelector::Name(name), reference)
            .await
    }
    /// T3 retained reviews/SSE resolve by immutable id, not a stale saved owner/name.
    // qual:api — T3 repo-id-keyed read/event handlers use this gate.
    pub async fn browser_repository_id(
        &self,
        headers: &HeaderMap,
        repo_id: u64,
        reference: Option<&str>,
    ) -> Result<BrowserGrant> {
        let session = self.session(headers).await?;
        self.browser_for_session(session, RepoSelector::Id(repo_id), reference)
            .await
    }
    /// Mutating handlers use this even when mounted outside protect().
    // qual:api — T3 annotation/viewed mutations use this browser-only CSRF gate.
    pub async fn browser_mutation_actor(
        &self,
        headers: &HeaderMap,
        name: &RepoName,
        reference: Option<&str>,
    ) -> Result<BrowserGrant> {
        let session = self.mutation_session(headers).await?;
        self.browser_for_session(session, RepoSelector::Name(name), reference)
            .await
    }
    // qual:api — T3 repo-id-keyed mutation handlers use this gate.
    pub async fn browser_mutation_id(
        &self,
        headers: &HeaderMap,
        repo_id: u64,
        reference: Option<&str>,
    ) -> Result<BrowserGrant> {
        let session = self.mutation_session(headers).await?;
        self.browser_for_session(session, RepoSelector::Id(repo_id), reference)
            .await
    }
    async fn mutation_session(&self, headers: &HeaderMap) -> Result<SessionRead> {
        self.check_origin(headers)?;
        let session = self.session(headers).await?;
        self.check_csrf(headers, &session.version.value)?;
        Ok(session)
    }
    async fn browser_for_session(
        &self,
        session: SessionRead,
        selector: RepoSelector<'_>,
        reference: Option<&str>,
    ) -> Result<BrowserGrant> {
        let token = Self::session_tokens(&session.version.value)?;
        let user_token = Secret::new(token.access.expose().to_owned())?;
        let result = selector
            .authorize(&self.github, reference, Some(&user_token))
            .await;
        self.invalidate_rejected(&session, &result).await?;
        let user = result?;
        let service = selector.authorize(&self.github, reference, None).await?;
        verify_repository_ids(user.id, service.id)?;
        let expires_at = token.access_expires.min(session.version.value.expires);
        validate_grant_expiry(expires_at)?;
        Ok(BrowserGrant {
            actor: session.version.value.actor,
            repository: user,
            expires_at,
        })
    }
    async fn invalidate_rejected(
        &self,
        session: &SessionRead,
        result: &Result<Repository>,
    ) -> Result<()> {
        match result {
            Err(error) if error.status == StatusCode::UNAUTHORIZED => {
                self.invalidate_version(session).await
            }
            _ => Ok(()),
        }
    }
    async fn invalidate_version(&self, session: &SessionRead) -> Result<()> {
        let mut revoked = session.version.value.clone();
        revoked.status = SessionStatus::Revoked;
        match self
            .storage
            .sessions
            .write(&session.key, &revoked, session.version.revision)
            .await
        {
            Ok(_) => Ok(()),
            Err(error) if error.code == "auth_conflict" => Ok(()), // A newer credential/logout is authoritative.
            Err(error) => Err(error),
        }
    }
}
fn verify_repository_ids(user: u64, service: u64) -> Result<()> {
    if user == service {
        Ok(())
    } else {
        Err(Error::forbidden())
    }
}
fn validate_grant_expiry(expires: chrono::DateTime<Utc>) -> Result<()> {
    if expires > Utc::now() {
        Ok(())
    } else {
        Err(login_required())
    }
}
