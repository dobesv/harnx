// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{now, Cache, CacheHandle};
use crate::{
    error::{Error, Result},
    github::RepoContext,
    model::{is_oid, Repository},
};
use std::path::Path;

impl Cache {
    pub async fn refresh(
        &self,
        handle: &mut CacheHandle,
        repo: &Repository,
        force: bool,
    ) -> Result<()> {
        handle.require_repository(repo)?;
        if handle.refresh_due(force, self.config.limits.fetch_interval) {
            self.refresh_heads(handle, repo).await?;
        }
        Ok(())
    }

    async fn refresh_heads(&self, handle: &mut CacheHandle, repo: &Repository) -> Result<()> {
        // Identity/permission failures do not disturb the current clone.
        let heads = self.head_inventory(repo).await?;
        let managed = !handle.local;
        let update = self.begin_update(handle).await?;
        self.fetch_heads(update.path(), repo, &heads, managed)
            .await?;
        update.finish(self, true).await
    }

    pub(super) async fn fetch(
        &self,
        path: &Path,
        repo: &Repository,
        refs: &[&str],
        guard: bool,
    ) -> Result<()> {
        for attempt in 0..2 {
            let credential = self
                .github
                .scoped_credential(RepoContext::Repository(repo))
                .await?;
            match self
                .git
                .fetch(
                    path,
                    &self.github.remote_url(&repo.name)?,
                    credential.secret(),
                    refs,
                    guard,
                )
                .await
            {
                Ok(()) => {
                    self.github
                        .confirm_credential(&credential, RepoContext::Repository(repo));
                    return Ok(());
                }
                Err(error) if attempt == 0 && error.code == "git_failed" => {
                    self.github
                        .discard_credential(&credential, RepoContext::Repository(repo))
                        .await
                }
                Err(error) => return Err(error),
            }
        }
        Err(Error::upstream())
    }

    /// Resolve pins from certified history or an independent proof for the exact SHA.
    pub async fn ensure_commits(
        &self,
        handle: &mut CacheHandle,
        repo: &Repository,
        ids: &[&str],
    ) -> Result<()> {
        handle.require_repository(repo)?;
        for id in ids {
            if !is_oid(id) {
                return Err(Error::invalid(
                    "snapshot requires full lowercase commit ids",
                ));
            }
            let present = self.git.resolve(&handle.path, id).await?.as_deref() == Some(id);
            if present && (handle.local || self.was_published(&handle.path, id).await?) {
                continue;
            }
            // An absent REST ref can authorize retained feedback via the default branch,
            // but it cannot authorize fetching this exact commit from a name-addressed remote.
            self.github
                .verified_commit(repo, id, None)
                .await
                .map_err(|error| {
                    if error.code == "ref_unavailable" {
                        Error::unavailable()
                    } else {
                        error
                    }
                })?;
            let managed = !handle.local;
            let update = self.begin_update(handle).await?;
            if !present {
                self.fetch_pin(update.path(), managed, repo, id).await?;
            }
            if managed {
                self.publish_roots(update.path(), String::new(), &[*id])
                    .await?;
            }
            update.finish(self, false).await?;
        }
        Ok(())
    }
}

impl Cache {
    async fn fetch_pin(
        &self,
        path: &Path,
        managed: bool,
        repo: &Repository,
        id: &str,
    ) -> Result<()> {
        self.fetch(path, repo, &[id], managed)
            .await
            .map_err(|error| {
                if error.code == "git_failed" {
                    Error::unavailable()
                } else {
                    error
                }
            })?;
        if self.git.resolve(path, id).await?.as_deref() != Some(id) {
            return Err(Error::unavailable());
        }
        Ok(())
    }
}

impl CacheHandle {
    fn refresh_due(&self, force: bool, interval: std::time::Duration) -> bool {
        force || now().saturating_sub(self._guard.last_fetch) >= interval.as_secs()
    }

    fn require_repository(&self, repo: &Repository) -> Result<()> {
        if self.repo_id != repo.id {
            return Err(Error::forbidden());
        }
        Ok(())
    }
}
