// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{now, Binding, Cache, CacheHandle};
use crate::error::{Error, Result};
use crate::git::directory_bytes;
use crate::policy;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

struct DiskEntry {
    path: PathBuf,
    id: u64,
    binding: Option<Binding>,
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
        let bytes = tokio::fs::read(path.join("harnx-review-binding.json"))
            .await
            .map_err(|_| Error::forbidden())?;
        if bytes.len() > policy::SIDECAR_BYTES {
            return Err(Error::forbidden());
        }
        serde_json::from_slice(&bytes).map_err(|_| Error::forbidden())
    }

    pub(super) async fn touch(handle: &CacheHandle) -> Result<()> {
        write_binding(
            &handle.path,
            &Binding {
                provenance: super::ObjectProvenance::VerifiedGithubHeads,
                repo_id: handle.repo_id,
                last_used: now(),
                last_fetch: handle._guard.last_fetch,
            },
        )
        .await
    }
    pub(super) async fn check_size(&self, path: &Path) -> Result<()> {
        let bytes = directory_bytes(path, self.config.limits.max_repo_bytes).await?;
        enforce_repo_size(bytes, self.config.limits.max_repo_bytes)
    }

    /// Holds the maintenance lock. Reserves worst-case growth before starting a fetch.
    // qual:allow(iosp) — Storage reservation must recheck capacity after each conditional eviction; preplanning deletes races active handles.
    pub(super) async fn reserve(&self, active: u64) -> Result<()> {
        self.sweep_locked(Some(active)).await?;
        let mut repos = self.disk_entries().await?;
        repos.sort_by_key(|entry| entry.binding.as_ref().map_or(u64::MAX, |b| b.last_used));
        let mut budget = StorageBudget::new(&repos, active, &self.config.limits)?;
        for entry in repos {
            if budget.has_room() {
                break;
            }
            if entry.evictable(active) && self.evict_if_idle(&entry).await? {
                budget.release(entry.bytes);
            }
        }
        budget.validate()?;
        Ok(())
    }

    // qual:allow(iosp) — Active-handle and sidecar checks must remain under the registry lock through the tombstone rename.
    async fn evict_if_idle(&self, entry: &DiskEntry) -> Result<bool> {
        let mut registry = self.entries.lock().await;
        if registry
            .get(&entry.id)
            .is_some_and(|entry| Arc::strong_count(entry) > 1 || entry.try_lock().is_err())
        {
            return Ok(false);
        }
        if Self::binding(&entry.path).await.ok().as_ref() != entry.binding.as_ref() {
            return Ok(false);
        }
        // Registering an active handle and renaming an idle clone are atomic under this lock.
        // Delete the tombstone only after unlocking, so new requests cannot observe a half-deleted clone.
        let tombstone = tempfile::Builder::new()
            .prefix(".clone-evict-")
            .tempdir_in(&self.config.cache_root)
            .map_err(|_| Error::internal())?;
        tokio::fs::rename(&entry.path, tombstone.path().join("repository"))
            .await
            .map_err(|_| Error::internal())?;
        registry.remove(&entry.id);
        drop(registry);
        tokio::fs::remove_dir_all(tombstone.path())
            .await
            .map_err(|_| Error::internal())?;
        Ok(true)
    }

    async fn disk_entries(&self) -> Result<Vec<DiskEntry>> {
        let mut entries = tokio::fs::read_dir(&self.config.cache_root)
            .await
            .map_err(|_| Error::internal())?;
        let mut result = Vec::new();
        while let Some(entry) = entries.next_entry().await.map_err(|_| Error::internal())? {
            if let Some(record) = self.inspect_disk_entry(entry).await? {
                result.push(record);
            }
            if result.len() > policy::CACHE_DIRECTORY_COUNT {
                return Err(Error::limit("cache directory count exceeded"));
            }
        }
        Ok(result)
    }

    async fn inspect_disk_entry(&self, entry: tokio::fs::DirEntry) -> Result<Option<DiskEntry>> {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return Ok(None);
        };
        let Ok(id) = name.parse::<u64>() else {
            return Ok(None);
        };
        // A damaged binding must not brick unrelated repos or be reused/evicted as trusted data.
        // Keep its size/count in quota accounting; operator can remove it while service is stopped.
        let binding = Self::binding(&entry.path())
            .await
            .ok()
            .filter(|binding| binding.repo_id == id);
        let bytes = directory_bytes(&entry.path(), self.config.limits.max_cache_bytes).await?;
        Ok(Some(DiskEntry {
            path: entry.path(),
            id,
            binding,
            bytes,
        }))
    }

    pub async fn sweep(&self) -> Result<()> {
        let _maintenance = self.maintenance.lock().await;
        self.sweep_locked(None).await
    }
    // qual:allow(iosp) — Expiry decisions and incomplete-clone cleanup must remain inside one maintenance-lock scope and recheck active handles per candidate.
    async fn sweep_locked(&self, except: Option<u64>) -> Result<()> {
        for entry in self.disk_entries().await? {
            if entry.should_reclaim(except, &self.config.limits) {
                self.evict_if_idle(&entry).await?;
            }
        }
        // Atomic publication leaves only hidden temporary directories after a hard crash.
        let mut entries = tokio::fs::read_dir(&self.config.cache_root)
            .await
            .map_err(|_| Error::internal())?;
        while let Some(entry) = entries.next_entry().await.map_err(|_| Error::internal())? {
            if entry.file_name().to_string_lossy().starts_with(".clone-") {
                tokio::fs::remove_dir_all(entry.path())
                    .await
                    .map_err(|_| Error::internal())?;
            }
        }
        Ok(())
    }
}

pub(super) async fn write_binding(path: &Path, binding: &Binding) -> Result<()> {
    let bytes = serde_json::to_vec(binding).map_err(|_| Error::internal())?;
    let temp = path.join("harnx-review-binding.json.tmp");
    tokio::fs::write(&temp, bytes)
        .await
        .map_err(|_| Error::internal())?;
    tokio::fs::rename(temp, path.join("harnx-review-binding.json"))
        .await
        .map_err(|_| Error::internal())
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
    fn should_reclaim(&self, except: Option<u64>, limits: &crate::config::Limits) -> bool {
        self.binding.as_ref().is_some_and(|binding| {
            except != Some(binding.repo_id)
                && (self.bytes > limits.max_repo_bytes
                    || now().saturating_sub(binding.last_used) >= limits.cache_idle_ttl.as_secs())
        })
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
    fn new(repos: &[DiskEntry], active: u64, limits: &crate::config::Limits) -> Result<Self> {
        let active = repos.iter().find(|entry| entry.id == active);
        let active_bytes = active.map_or(0, |entry| entry.bytes);
        // Replacing actual bytes with the reservation is valid only if the clone still fits.
        // Evicting an unrelated repository cannot repair an oversized active one.
        enforce_repo_size(active_bytes, limits.max_repo_bytes)?;
        Ok(Self {
            bytes: repos.iter().map(|entry| entry.bytes).sum(),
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
