// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{disk::write_binding, now, Binding, Cache, CacheHandle, ObjectProvenance};
use crate::error::{Error, Result};
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use tokio::sync::MutexGuard;

/// Keep Git writes outside the published namespace until objects, refs and binding fit.
/// The existing clone moves on the same filesystem: no second pack or extra reservation.
/// On cancellation or failure TempDir discards it before releasing the maintenance lock.
struct StagedClone {
    _temp: TempDir,
    path: PathBuf,
    destination: PathBuf,
}

impl StagedClone {
    /// Caller owns both the repository and maintenance locks.
    async fn stage_managed(cache: &Cache, handle: &CacheHandle) -> Result<Self> {
        let live = handle.managed_path(cache)?;
        cache.reserve(handle.repo_id).await?;
        let temp = tempfile::Builder::new()
            .prefix(".clone-update-")
            .tempdir_in(&cache.config.cache_root)
            .map_err(|_| Error::internal())?;
        let path = temp.path().join("repository");
        // These two directory renames are synchronous. A cancelled async rename could
        // finish after the id lock was released and move a replacement clone instead.
        std::fs::rename(&live, &path).map_err(|_| Error::internal())?;
        Ok(Self {
            _temp: temp,
            path,
            destination: live,
        })
    }

    fn publish(self) -> Result<()> {
        std::fs::rename(&self.path, &self.destination).map_err(|_| Error::internal())
    }
}

impl CacheHandle {
    fn managed_path(&self, cache: &Cache) -> Result<PathBuf> {
        let path = cache.config.cache_root.join(self.repo_id.to_string());
        // A caller-visible path isn't authority to rename an operator checkout.
        if self.path != path {
            return Err(Error::forbidden());
        }
        Ok(path)
    }
}

pub(super) struct CacheUpdate<'a> {
    stage: Option<StagedClone>,
    handle: &'a mut CacheHandle,
    _maintenance: MutexGuard<'a, ()>,
}

impl Cache {
    /// Lock order is repository handle, then maintenance. The caller must keep both
    /// until publication; local fetches serialize too but never move the user's checkout.
    pub(super) async fn begin_update<'a>(
        &'a self,
        handle: &'a mut CacheHandle,
    ) -> Result<CacheUpdate<'a>> {
        let maintenance = self.maintenance.lock().await;
        let stage = if handle.local {
            None
        } else {
            Some(StagedClone::stage_managed(self, handle).await?)
        };
        Ok(CacheUpdate {
            stage,
            handle,
            _maintenance: maintenance,
        })
    }
}

impl CacheUpdate<'_> {
    pub(super) fn path(&self) -> &Path {
        self.stage
            .as_ref()
            .map_or(&self.handle.path, |stage| &stage.path)
    }

    pub(super) async fn finish(self, cache: &Cache, refreshed: bool) -> Result<()> {
        let last_fetch = if refreshed {
            now()
        } else {
            self.handle._guard.last_fetch
        };
        if let Some(stage) = self.stage {
            let binding = Binding {
                provenance: ObjectProvenance::VerifiedGithubHeads,
                repo_id: self.handle.repo_id,
                last_used: now(),
                last_fetch,
            };
            write_binding(&stage.path, &binding).await?;
            cache.check_size(&stage.path).await?;
            stage.publish()?;
        }
        self.handle._guard.last_fetch = last_fetch;
        Ok(())
    }
}
