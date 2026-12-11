// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{now, Cache, CacheHandle, HEADS};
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
        self.fetch(&handle.path, repo, &[HEADS], !handle.local)
            .await?;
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

    /// A cold replica fetches current refs, then requests each missing full commit from this same remote.
    pub async fn ensure_commits(
        &self,
        handle: &mut CacheHandle,
        repo: &Repository,
        ids: &[&str],
    ) -> Result<()> {
        for id in ids {
            if !is_oid(id) {
                return Err(Error::invalid(
                    "snapshot requires full lowercase commit ids",
                ));
            }
            if self.git.resolve(&handle.path, id).await?.as_deref() == Some(id) {
                continue;
            }
            let _maintenance = self.maintenance.lock().await;
            if !handle.local {
                self.reserve(repo.id).await?;
            }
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
            if !handle.local {
                self.check_size(&handle.path).await?;
            }
        }
        Ok(())
    }

    pub async fn default_branch(&self, repo: &Repository) -> Result<String> {
        let mut output = None;
        for attempt in 0..2 {
            let token = self.github.credential().await?;
            let result = self
                .git
                .run(
                    None,
                    &[
                        "ls-remote",
                        "--symref",
                        "--",
                        &self.github.remote_url(&repo.name)?,
                        "HEAD",
                    ],
                    Some(&token),
                    None,
                )
                .await?;
            if result.success {
                output = Some(result);
                break;
            }
            if attempt == 0 {
                self.github.invalidate_credential().await;
            } else {
                result.checked()?;
            }
        }
        let output = output.ok_or_else(Error::upstream)?;
        for line in output.text()?.lines() {
            if let Some(branch) = line
                .strip_prefix("ref: refs/heads/")
                .and_then(|s| s.strip_suffix("\tHEAD"))
            {
                crate::model::validate_ref(branch)?;
                return Ok(branch.to_owned());
            }
        }
        Err(Error::new(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "empty_repository",
            "remote HEAD has no default branch",
        ))
    }
}
