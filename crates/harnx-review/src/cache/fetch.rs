// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{now, Cache, CacheHandle};
use crate::{
    error::{Error, Result},
    model::{is_oid, Repository},
};
use std::path::Path;

impl Cache {
    // qual:allow(iosp) — Fetch eligibility depends on the locked handle timestamp; reserve/fetch/touch ordering must stay visible for local-index and cache-budget safety.
    pub async fn refresh(
        &self,
        handle: &mut CacheHandle,
        repo: &Repository,
        force: bool,
    ) -> Result<()> {
        handle.require_repository(repo)?;
        if !force
            && now().saturating_sub(handle._guard.last_fetch)
                < self.config.limits.fetch_interval.as_secs()
        {
            return Ok(());
        }
        let _maintenance = self.maintenance.lock().await;
        if !handle.local {
            self.reserve(repo.id).await?;
        }
        self.fetch_heads(&handle.path, repo, !handle.local).await?;
        handle._guard.last_fetch = now();
        if !handle.local {
            self.check_size(&handle.path).await?;
            Self::touch(handle).await?;
        }
        Ok(())
    }

    pub(super) async fn fetch(
        &self,
        path: &Path,
        repo: &Repository,
        refs: &[&str],
        guard: bool,
    ) -> Result<()> {
        for attempt in 0..2 {
            let token = self.github.credential().await?;
            match self
                .git
                .fetch(
                    path,
                    &self.github.remote_url(&repo.name)?,
                    &token,
                    refs,
                    guard,
                )
                .await
            {
                Ok(()) => return Ok(()),
                Err(error) if attempt == 0 && error.code == "git_failed" => {
                    self.github.invalidate_credential().await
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
            let _maintenance = self.maintenance.lock().await;
            if !handle.local {
                self.reserve(repo.id).await?;
            }
            if !present {
                self.fetch_pin(handle, repo, id).await?;
            }
            if !handle.local {
                self.publish_roots(&handle.path, String::new(), &[*id])
                    .await?;
                self.check_size(&handle.path).await?;
            }
        }
        Ok(())
    }
}

impl Cache {
    async fn fetch_pin(&self, handle: &CacheHandle, repo: &Repository, id: &str) -> Result<()> {
        self.fetch(&handle.path, repo, &[id], !handle.local)
            .await
            .map_err(|error| {
                if error.code == "git_failed" {
                    Error::unavailable()
                } else {
                    error
                }
            })?;
        if self.git.resolve(&handle.path, id).await?.as_deref() != Some(id) {
            return Err(Error::unavailable());
        }
        Ok(())
    }
}

impl CacheHandle {
    fn require_repository(&self, repo: &Repository) -> Result<()> {
        if self.repo_id != repo.id {
            return Err(Error::forbidden());
        }
        Ok(())
    }
}
