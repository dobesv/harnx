// SPDX-License-Identifier: MIT OR Apache-2.0

//! On-disk layout: bindings, the LRU marker, stages, tombstones, quota and sweep.

use super::layout::{
    is_directory, remove_git_residue, remove_tree, stage_id, tombstone_id, used_time, BINDING,
    NONCE_LEN, TOMBSTONE_PREFIX,
};
use super::{locks::Held, Binding, Cache};
use crate::error::{Error, Result};
use crate::git::directory_bytes;
use crate::policy;
use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

struct DiskEntry {
    path: PathBuf,
    id: u64,
    binding: Option<Binding>,
    used: Option<SystemTime>,
    bytes: u64,
}

impl Cache {
    pub(super) async fn binding(path: &Path) -> Result<Binding> {
        let metadata = tokio::fs::symlink_metadata(path)
            .await
            .map_err(|_| Error::internal())?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(Error::forbidden());
        }
        let bytes = tokio::fs::read(path.join(BINDING))
            .await
            .map_err(|_| Error::forbidden())?;
        if bytes.len() > policy::SIDECAR_BYTES {
            return Err(Error::forbidden());
        }
        serde_json::from_slice(&bytes).map_err(|_| Error::forbidden())
    }

    /// Holds the maintenance lock. Reserves worst-case growth for `active` before a fetch:
    /// a repository slot too when `active` has no clone yet.
    pub(super) async fn reserve(&self, active: u64, maintenance: &Held) -> Result<()> {
        self.reserve_target(active, self.config.limits.max_repo_bytes, maintenance)
            .await
    }

    /// Metadata-only publication reserves its bounded final size, not another full transfer.
    // qual:allow(iosp) — Storage reservation must recheck capacity after each conditional eviction; preplanning deletes races other processes.
    pub(super) async fn reserve_target(
        &self,
        active: u64,
        target_bytes: u64,
        maintenance: &Held,
    ) -> Result<()> {
        self.sweep_locked(Some(active), maintenance).await?;
        let (mut repos, extra) = self.disk_entries().await?;
        repos.sort_by_key(|entry| entry.last_used());
        let mut budget = StorageBudget::new(&repos, extra, active, &self.config.limits)?;
        budget.repo_cap = target_bytes;
        // Even releasing every reader/writer cannot reclaim untrusted directories. Fail
        // before evicting healthy clones when only operator removal could admit this work.
        let mut reclaimable = StorageBudget::new(&repos, 0, active, &self.config.limits)?;
        reclaimable.repo_cap = target_bytes;
        for entry in &repos {
            // A condemned clone may have lost its binding halfway through deletion.
            // Its remaining occupancy is still transient while the finalizer holds locks.
            // Finalizers don't take maintenance, so one may have finished since the scan:
            // it clears the marker last, so without a marker its directory is already gone.
            // Nothing can publish a new clone there while maintenance is held.
            if entry.evictable(active)
                || self.locks.is_condemned(entry.id)?
                || !is_directory(&entry.path).await?
            {
                reclaimable.release(entry.bytes);
            }
        }
        if !reclaimable.has_room() {
            return Err(permanent_capacity());
        }
        for entry in repos {
            if budget.has_room() {
                break;
            }
            if entry.evictable(active) && self.evict(&entry, maintenance).await? {
                budget.release(entry.bytes);
            }
        }
        budget.validate()
    }

    /// Holds the maintenance lock. Renames an idle repository to a tombstone and deletes it.
    /// Only tries the victim's locks: a busy victim is skipped, never waited for.
    // qual:allow(iosp) — both victim locks must stay held across the recheck and the rename; splitting the scope reopens the race with readers.
    async fn evict(&self, entry: &DiskEntry, maintenance: &Held) -> Result<bool> {
        let Some(_write) = self.locks.try_write(entry.id)? else {
            return Ok(false);
        };
        let Some(_read) = self.locks.try_read_exclusive(entry.id)? else {
            return Ok(false);
        };
        // A reader may have touched it, or a writer replaced it, since the scan.
        if self.locks.is_condemned(entry.id)?
            || used_time(&entry.path).await != entry.used
            || Self::binding(&entry.path).await.ok() != entry.binding
        {
            return Ok(false);
        }
        let tombstone = tempfile::Builder::new()
            .prefix(&format!("{TOMBSTONE_PREFIX}{}-", entry.id))
            .rand_bytes(NONCE_LEN)
            .tempdir_in(&self.config.cache_root)
            .map_err(|_| Error::internal())?
            .keep();
        std::fs::rename(&entry.path, tombstone.join("repository"))
            .map_err(|_| Error::internal())?;
        remove_tree(tombstone, (maintenance.clone(), _write, _read)).await?;
        Ok(true)
    }

    /// Every published or condemned repository, plus the bytes of stages and tombstones.
    // qual:allow(iosp) — one directory walk classifies repositories, stages and tombstones and stops at the directory-count cap.
    async fn disk_entries(&self) -> Result<(Vec<DiskEntry>, u64)> {
        let mut entries = tokio::fs::read_dir(&self.config.cache_root)
            .await
            .map_err(|_| Error::internal())?;
        let mut repos = Vec::new();
        let mut extra = 0u64;
        while let Some(entry) = entries.next_entry().await.map_err(|_| Error::internal())? {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !is_directory(&entry.path()).await? {
                continue;
            }
            if let Ok(id) = name.parse::<u64>() {
                repos.push(self.inspect(entry.path(), id).await?);
            } else if stage_id(&name).is_some() || tombstone_id(&name).is_some() {
                extra = extra.saturating_add(
                    directory_bytes(&entry.path(), self.config.limits.max_cache_bytes).await?,
                );
            }
            if repos.len() > policy::CACHE_DIRECTORY_COUNT {
                return Err(Error::limit("cache directory count exceeded"));
            }
        }
        Ok((repos, extra))
    }

    async fn inspect(&self, path: PathBuf, id: u64) -> Result<DiskEntry> {
        // A damaged binding must not brick unrelated repos or be reused/evicted as trusted data.
        // Keep its size/count in quota accounting; operator can remove it while service is stopped.
        let binding = Self::binding(&path)
            .await
            .ok()
            .filter(|binding| binding.repo_id == id);
        let bytes = directory_bytes(&path, self.config.limits.max_cache_bytes).await?;
        let used = used_time(&path).await;
        Ok(DiskEntry {
            path,
            id,
            binding,
            used,
            bytes,
        })
    }

    /// Startup and hourly. Skips the round when another process holds maintenance.
    pub async fn sweep(&self) -> Result<()> {
        let Some(_maintenance) = self.locks.try_maintenance()? else {
            return Ok(());
        };
        self.sweep_locked(None, &_maintenance).await
    }

    /// Holds the maintenance lock. Touches only new-format names and never follows links;
    /// anything else in the root (an old `instances/` tree, old residues) is the operator's.
    // qual:allow(iosp) — Each candidate's try-locks, recheck and deletion must stay in one maintenance scope.
    async fn sweep_locked(&self, except: Option<u64>, maintenance: &Held) -> Result<()> {
        let root = &self.config.cache_root;
        let mut entries = tokio::fs::read_dir(root)
            .await
            .map_err(|_| Error::internal())?;
        while let Some(entry) = entries.next_entry().await.map_err(|_| Error::internal())? {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !is_directory(&entry.path()).await? {
                continue;
            }
            if tombstone_id(&name).is_some() {
                remove_tree(entry.path(), maintenance.clone()).await?;
            } else if let Some(id) = stage_id(&name).filter(|id| Some(*id) != except) {
                // A live writer holds the write lock for as long as its stage can change.
                if let Some(write) = self.locks.try_write(id)? {
                    remove_tree(entry.path(), (maintenance.clone(), write)).await?;
                }
            }
        }
        for id in self.locks.condemned()? {
            if Some(id) != except {
                self.finish_condemned(id).await?;
            }
        }
        let (repos, _) = self.disk_entries().await?;
        for entry in repos {
            if Some(entry.id) == except {
                continue;
            }
            if entry.should_reclaim(&self.config.limits) {
                self.evict(&entry, maintenance).await?;
            } else if let Some(_write) = self.locks.try_write(entry.id)? {
                remove_git_residue(&entry.path, _write).await?;
            }
        }
        Ok(())
    }

    /// A writer died before deleting its condemned repository.
    async fn finish_condemned(&self, id: u64) -> Result<()> {
        let Some(_write) = self.locks.try_write(id)? else {
            return Ok(());
        };
        let Some(_read) = self.locks.try_read_exclusive(id)? else {
            return Ok(());
        };
        // Blocking work needs copies for cancellation; originals exclude rivals until
        // the condemned marker is gone, not just until the directory has been removed.
        remove_tree(self.repo_path(id), (_write.clone(), _read.clone())).await?;
        self.locks.clear_condemned(id)
    }
}

pub(super) fn permanent_capacity() -> Error {
    Error::limit("cache full; unbound repositories require operator removal")
}

pub(super) fn is_permanent_capacity(error: &Error) -> bool {
    let capacity = permanent_capacity();
    error.code == capacity.code && error.message == capacity.message
}

fn enforce_repo_size(bytes: u64, cap: u64) -> Result<()> {
    if bytes > cap {
        return Err(Error::limit("repository disk limit exceeded"));
    }
    Ok(())
}

impl DiskEntry {
    fn evictable(&self, active: u64) -> bool {
        self.binding.is_some() && self.id != active
    }

    /// Seconds since the Unix epoch of the last recorded read; a clone without a marker
    /// falls back to the binding's write time.
    /// The shared LRU marker's mtime, or the binding's coarser `last_used` without one.
    fn last_used(&self) -> SystemTime {
        self.used
            .or_else(|| {
                let seconds = self.binding.as_ref()?.last_used;
                SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
            })
            .unwrap_or(SystemTime::UNIX_EPOCH)
    }

    // qual:allow(iosp) — the oversize and idle tests read one entry and are clearer side by side.
    fn should_reclaim(&self, limits: &crate::config::Limits) -> bool {
        let idle = SystemTime::now()
            .duration_since(self.last_used())
            .unwrap_or_default();
        self.binding.is_some()
            && (self.bytes > limits.max_repo_bytes || idle >= limits.cache_idle_ttl)
    }
}

struct StorageBudget {
    bytes: u64,
    count: usize,
    active_bytes: u64,
    active_exists: bool,
    repo_cap: u64,
    cache_cap: u64,
    count_cap: usize,
}
impl StorageBudget {
    fn new(
        repos: &[DiskEntry],
        extra: u64,
        active: u64,
        limits: &crate::config::Limits,
    ) -> Result<Self> {
        let active = repos.iter().find(|entry| entry.id == active);
        let active_bytes = active.map_or(0, |entry| entry.bytes);
        // Replacing actual bytes with the reservation is valid only if the clone still fits.
        // Evicting an unrelated repository cannot repair an oversized active one.
        enforce_repo_size(active_bytes, limits.max_repo_bytes)?;
        Ok(Self {
            bytes: repos
                .iter()
                .map(|entry| entry.bytes)
                .sum::<u64>()
                .saturating_add(extra),
            count: repos.len(),
            active_bytes,
            active_exists: active.is_some(),
            repo_cap: limits.max_repo_bytes,
            cache_cap: limits.max_cache_bytes,
            count_cap: limits.max_repositories,
        })
    }
    fn has_room(&self) -> bool {
        self.bytes
            .saturating_sub(self.active_bytes)
            .saturating_add(self.repo_cap)
            <= self.cache_cap
            && (self.count < self.count_cap || self.active_exists && self.count == self.count_cap)
    }
    fn release(&mut self, bytes: u64) {
        self.bytes = self.bytes.saturating_sub(bytes);
        self.count -= 1;
    }
    fn validate(&self) -> Result<()> {
        if !self.has_room() {
            return Err(Error::limit(
                "cache full; active repositories cannot be evicted",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod tests;
