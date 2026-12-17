// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pinned commits: served once reachable from the published roots, fetched by a writer
//! after GitHub proves they belong to the repository.

use super::fetch::{unavailable_for_git_failure, unavailable_for_missing_ref};
use super::{jobs::Work, Cache, CacheHandle, WriteLease};
use crate::{
    error::{Error, Result},
    git::Supervision,
    model::{is_oid, Repository},
};
use std::path::Path;

impl Cache {
    /// Resolve pins from certified history or an independent proof for the exact SHA.
    /// A missing pin is fetched by a detached job; past `prepare_wait` this answers `preparing`.
    // qual:allow(iosp) — each pin is checked, proven with GitHub, then fetched through the handoff; the steps are ordered per pin.
    pub async fn ensure_commits(
        &self,
        handle: &mut CacheHandle,
        repo: &Repository,
        ids: &[&str],
    ) -> Result<()> {
        handle.require_repository(repo)?;
        if ids.iter().any(|id| !is_oid(id)) {
            return Err(Error::invalid(
                "snapshot requires full lowercase commit ids",
            ));
        }
        // Every handoff can replace the clone and lose *any* earlier pin. Start validation
        // over under the new lease, with bounded retries if other workers keep evicting it.
        let attempts = ids
            .len()
            .saturating_mul(crate::policy::CACHE_ACQUIRE_ATTEMPTS);
        for _ in 0..attempts {
            let Some(id) = self.missing_pin(handle, ids).await? else {
                return Ok(());
            };
            // An absent REST ref can authorize retained feedback via the default branch,
            // but it cannot authorize fetching this exact commit from a name-addressed remote.
            self.github
                .verified_commit(repo, id, None)
                .await
                .map_err(unavailable_for_missing_ref)?;
            if handle.local {
                self.fetch_pin(&handle.path, repo, id, None).await?;
            } else {
                Self::hand_off(handle);
                self.prepare(repo, Work::Commit(id.to_owned())).await?;
                self.reopen(handle).await?;
            }
        }
        match self.missing_pin(handle, ids).await? {
            None => Ok(()),
            Some(_) => Err(Error::unavailable()),
        }
    }

    /// The entire set must be present and certified under one uninterrupted read lease.
    async fn missing_pin<'a>(
        &self,
        handle: &CacheHandle,
        ids: &[&'a str],
    ) -> Result<Option<&'a str>> {
        for id in ids {
            if !self.commit_ready(&handle.path, handle.local, id).await? {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    /// Present, and for a managed clone reachable from the published roots.
    pub async fn commit_ready(&self, path: &Path, local: bool, id: &str) -> Result<bool> {
        let present = self.git.resolve(path, id).await?.as_deref() == Some(id);
        Ok(present && (local || self.was_published(path, id).await?))
    }

    /// Writer job: fetch and publish one commit GitHub has proven belongs to `repo`.
    /// Callers must verify the commit with GitHub first.
    // qual:allow(iosp) — recovery, bounded admission, proof verification and publication must run under the same write lease in this order.
    pub async fn fetch_commit(
        &self,
        lease: &WriteLease,
        repo: &Repository,
        id: &str,
    ) -> Result<()> {
        let id_repo = lease.require(repo)?;
        if !is_oid(id) {
            return Err(Error::invalid(
                "snapshot requires full lowercase commit ids",
            ));
        }
        self.recover(lease).await?;
        let path = self.repo_path(id_repo);
        if !super::layout::is_directory(&path).await? {
            self.clone_repository(lease, repo).await?;
        }
        if self.commit_ready(&path, false, id).await? {
            return Ok(());
        }
        let missing = self.git.resolve(&path, id).await?.as_deref() != Some(id);
        let maintenance = if missing {
            self.grow(lease, repo, &path, &[id])
                .await
                .map_err(unavailable_for_git_failure)?
        } else {
            self.locks
                .maintenance_within(self.config.limits.fetch_timeout)
                .await?
        };
        let references = [format!("{}{id}", super::publication::PUBLISHED)];
        let projected = self.publication_size(&path, &references, None).await?;
        let maintenance = self
            .accept_publication(lease, maintenance, projected)
            .await?;
        if !missing {
            self.reserve_target(id_repo, projected, &maintenance)
                .await?;
        }
        if missing && self.git.resolve(&path, id).await?.as_deref() != Some(id) {
            return Err(Error::unavailable());
        }
        let files = [lease.file(), maintenance.file()];
        let supervision = Supervision {
            locks: &files,
            timeout: self.config.limits.git_timeout,
        };
        let published = self
            .publish_roots(&path, String::new(), &[id], Some(&supervision))
            .await;
        self.check_growth(lease, &path, maintenance, published)
            .await
            .map(drop)
    }

    async fn fetch_pin(
        &self,
        path: &Path,
        repo: &Repository,
        id: &str,
        supervision: Option<&Supervision<'_>>,
    ) -> Result<()> {
        self.fetch(path, repo, &[id], supervision)
            .await
            .map_err(unavailable_for_git_failure)?;
        if self.git.resolve(path, id).await?.as_deref() != Some(id) {
            return Err(Error::unavailable());
        }
        Ok(())
    }
}
