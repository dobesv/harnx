// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    login_required,
    secrets::{constant_eq, digest},
    Auth, AuthorizedRepository,
};
use crate::{
    error::{Error, Result},
    model::{RepoName, Repository},
};
use axum::http::{header, HeaderMap};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq, Ord, PartialOrd)]
pub enum MachineScope {
    #[serde(rename = "reviews:read")]
    Read,
    #[serde(rename = "reviews:reply")]
    Reply,
    #[serde(rename = "reviews:resolve")]
    Resolve,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineGrant {
    pub principal: String,
    pub token_sha256: String,
    pub repo_ids: BTreeSet<u64>,
    pub scopes: BTreeSet<MachineScope>,
    pub expires_at: DateTime<Utc>,
}
#[derive(Clone, Debug, Serialize)]
pub struct MachineActor {
    pub principal: String,
}

pub(super) fn validate_grants(grants: &[MachineGrant]) -> anyhow::Result<()> {
    for (i, grant) in grants.iter().enumerate() {
        anyhow::ensure!(
            !grant.principal.is_empty()
                && grant.principal.len() <= 128
                && grant
                    .principal
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)),
            "invalid machine principal"
        );
        anyhow::ensure!(
            grant.token_sha256.len() == 64
                && grant
                    .token_sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "machine credential must be lowercase SHA-256 hash"
        );
        anyhow::ensure!(
            !grant.repo_ids.is_empty() && !grant.repo_ids.contains(&0) && !grant.scopes.is_empty(),
            "machine grants require immutable repository ids and explicit scopes"
        );
        anyhow::ensure!(
            !grants[..i]
                .iter()
                .any(|g| g.token_sha256 == grant.token_sha256),
            "duplicate machine credential hash"
        );
    }
    Ok(())
}

impl Auth {
    /// URL lookup authenticates before metadata lookup, then checks the canonical immutable id.
    /// The returned proof is the backend authorization of `name` at `reference`, checked
    /// against the machine grant's repository ids and scope.
    pub async fn machine_repository_lookup(
        &self,
        headers: &HeaderMap,
        name: &RepoName,
        reference: Option<&str>,
        scope: MachineScope,
    ) -> Result<(MachineActor, AuthorizedRepository)> {
        name.validate()?;
        let grant = self.machine_credential(headers)?;
        if grant.expires_at <= Utc::now() || !grant.scopes.contains(&scope) {
            return Err(Error::forbidden());
        }
        let repo = self.github.authorize(name, reference).await?;
        verify_machine_scope(grant, repo.id, scope)?;
        Ok((
            MachineActor {
                principal: grant.principal.clone(),
            },
            AuthorizedRepository::new(repo, reference),
        ))
    }
    /// T3 machine routes use this gate, never browser_repository or a caller-supplied actor.
    // qual:api — T3 machine routes require this scoped gate, never a browser actor.
    pub async fn machine_repository(
        &self,
        headers: &HeaderMap,
        name: &RepoName,
        expected_id: u64,
        reference: Option<&str>,
        scope: MachineScope,
    ) -> Result<(MachineActor, Repository)> {
        name.validate()?;
        let grant = self.machine_grant(headers, expected_id, scope)?;
        let repo = self.github.authorize(name, reference).await?;
        if repo.id != expected_id {
            return Err(Error::forbidden());
        }
        Ok((
            MachineActor {
                principal: grant.principal.clone(),
            },
            repo,
        ))
    }
    fn machine_grant(
        &self,
        headers: &HeaderMap,
        repo_id: u64,
        scope: MachineScope,
    ) -> Result<&MachineGrant> {
        let grant = self.machine_credential(headers)?;
        verify_machine_scope(grant, repo_id, scope)?;
        Ok(grant)
    }
    fn machine_credential(&self, headers: &HeaderMap) -> Result<&MachineGrant> {
        let token = machine_bearer(headers)?;
        let hash = digest(token);
        let mut found = None;
        for candidate in &self.machines {
            if constant_eq(&hash, &candidate.token_sha256) {
                found = Some(candidate);
            }
        }
        found.ok_or_else(login_required)
    }
}

impl Auth {
    /// T3 machine review routes use immutable ids so stale owner/name labels cannot retarget feedback.
    pub async fn machine_repository_id(
        &self,
        headers: &HeaderMap,
        repo_id: u64,
        reference: Option<&str>,
        scope: MachineScope,
    ) -> Result<(MachineActor, Repository)> {
        let grant = self.machine_grant(headers, repo_id, scope)?;
        let repo = self
            .github
            .authorize_id_with_token(repo_id, reference, None)
            .await?;
        Ok((
            MachineActor {
                principal: grant.principal.clone(),
            },
            repo,
        ))
    }
}

fn machine_bearer(headers: &HeaderMap) -> Result<&str> {
    // No cookie fallback and no browser+machine credential mixing on agent routes.
    if headers.contains_key(header::COOKIE) {
        return Err(login_required());
    }
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let token = values
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(login_required)?;
    if values.next().is_some()
        || token.len() < super::config::MACHINE_KEY_MIN_BYTES
        || token.len() > super::config::MACHINE_KEY_MAX_BYTES
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    {
        return Err(login_required());
    }
    Ok(token)
}
fn verify_machine_scope(grant: &MachineGrant, repo_id: u64, scope: MachineScope) -> Result<()> {
    if grant.expires_at <= Utc::now()
        || !grant.repo_ids.contains(&repo_id)
        || !grant.scopes.contains(&scope)
    {
        Err(Error::forbidden())
    } else {
        Ok(())
    }
}
