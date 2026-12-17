// SPDX-License-Identifier: MIT OR Apache-2.0

//! Writers: election, recovery, growth under quota, oversize deletion and cold clones.
//!
//! Every mutation of a managed repository runs under a [`WriteLease`]. On Unix, Git commands
//! that write run under the supervisor and inherit the lease's lock descriptors (and the
//! maintenance lock's while the cache can grow), so no other process can take the write lock
//! while any git that could still write is alive, even after this process is SIGKILLed.

use super::{layout, now, Binding, Cache, CacheHandle, Entry, ObjectProvenance};
use crate::{
    error::{Error, Result},
    git::Supervision,
    model::Repository,
    policy,
};
use std::{path::Path, sync::Arc, time::Duration};

/// The write lock of one repository, held by this process. `Send + 'static`, so it can move
/// into a spawned task; dropping it releases the lock (inherited copies in a still-running
/// supervised git keep it held until that git is gone).
///
/// The file lock alone excludes other writers, in this process too (each acquisition opens
/// its own descriptor). It deliberately doesn't take `Entry::checkout`: that mutex serializes
/// local-checkout requests, which must not wait behind a managed clone that can run for an
/// hour in a detached job.
pub struct WriteLease {
    repo_id: u64,
    _entry: Arc<Entry>,
    write: super::locks::Held,
}

impl WriteLease {
    pub fn repo_id(&self) -> u64 {
        self.repo_id
    }
}

impl Cache {
    /// Elects this caller as the repository's writer without waiting. `None` means a writer
    /// is running in this process or another one.
    pub fn try_elect(&self, id: u64) -> Result<Option<WriteLease>> {
        let entry = self.entry(id)?;
        Ok(self.locks.try_write(id)?.map(|write| WriteLease {
            repo_id: id,
            _entry: entry,
            write,
        }))
    }

    // qual:api
    /// Waits to become the repository's writer. Callers must not hold its read lease.
    pub async fn elect(&self, id: u64) -> Result<WriteLease> {
        let entry = self.entry(id)?;
        self.elect_with(id, entry).await
    }

    pub(super) async fn elect_with(&self, id: u64, entry: Arc<Entry>) -> Result<WriteLease> {
        let write = self.locks.write(id).await?;
        Ok(WriteLease {
            repo_id: id,
            _entry: entry,
            write,
        })
    }

    /// Handoff rule: give up the read lease before waiting for a writer job.
    pub(super) fn hand_off(handle: &mut CacheHandle) {
        handle.lease = None;
    }

    /// Takes the read lease back after a writer job and revalidates the clone.
    // qual:allow(iosp) — the clone is revalidated under the lease it just took, in this order.
    pub(super) async fn reopen(&self, handle: &mut CacheHandle) -> Result<()> {
        let id = handle.repo_id;
        // The preparation budget may already be spent. A competing cleanup must not
        // turn this handoff into an unbounded wait after the job's outcome was received.
        let read = self.locks.try_read(id)?.ok_or_else(Error::preparing)?;
        if self.locks.is_condemned(id)? {
            return Err(Error::limit("repository disk limit exceeded"));
        }
        if !layout::is_directory(&handle.path).await? {
            return Err(Error::unavailable());
        }
        if Self::binding(&handle.path).await?.repo_id != id {
            return Err(Error::forbidden());
        }
        handle.lease = Some(read);
        Ok(())
    }

    /// Run by every writer after election. Holding the write lock means no orphaned writer
    /// is alive, so anything it left behind can go.
    pub(super) async fn recover(&self, lease: &WriteLease) -> Result<()> {
        let id = lease.repo_id;
        layout::remove_stages(&self.config.cache_root, id, &lease.write).await?;
        if self.locks.is_condemned(id)? {
            self.delete_condemned(lease).await?;
            return Err(Error::limit("repository disk limit exceeded"));
        }
        let path = self.repo_path(id);
        if !layout::is_directory(&path).await? {
            return Ok(());
        }
        layout::remove_git_residue(&path, lease.write.clone()).await?;
        // A dead writer may have installed a pack the quota poll never saw.
        if self.over_repo_cap(&path).await? {
            self.locks.condemn(id)?;
            self.delete_condemned(lease).await?;
            return Err(Error::limit("repository disk limit exceeded"));
        }
        Ok(())
    }

    pub(super) async fn over_repo_cap(&self, path: &Path) -> Result<bool> {
        let cap = self.config.limits.max_repo_bytes;
        Ok(crate::git::directory_bytes(path, cap).await? > cap)
    }

    /// Waits for readers to drain, then deletes the condemned clone in place. Only the write
    /// lock is held, never maintenance, so admission and other repositories carry on.
    pub(super) async fn delete_condemned(&self, lease: &WriteLease) -> Result<()> {
        let id = lease.repo_id;
        let _exclusive = self.locks.read_exclusive(id).await?;
        // Retain reader exclusion through marker removal; the blocking copy also
        // keeps deletion safe if this waiter is cancelled.
        layout::remove_tree(
            self.repo_path(id),
            (lease.write.clone(), _exclusive.clone()),
        )
        .await?;
        self.locks.clear_condemned(id)
    }

    /// Fetches `ids` into the live clone under quota admission. Whatever the fetch returns,
    /// git has been reaped when it does, and the clone is measured: over the cap, it is
    /// condemned before any ref is published and deleted once readers finish. Returns the
    /// maintenance reservation, which the caller retains through metadata preflight and
    /// publication. Metadata-only pins use bounded admission instead of this transfer path.
    pub(super) async fn grow(
        &self,
        lease: &WriteLease,
        repo: &Repository,
        path: &Path,
        ids: &[&str],
    ) -> Result<super::locks::Held> {
        let maintenance = self
            .locks
            .maintenance_within(self.config.limits.fetch_timeout)
            .await?;
        self.reserve(lease.repo_id, &maintenance).await?;
        let files = [lease.write.file(), maintenance.file()];
        let supervision = Supervision {
            locks: &files,
            timeout: self.config.limits.fetch_timeout,
        };
        let fetched = self.fetch(path, repo, ids, Some(&supervision)).await;
        self.check_growth(lease, path, maintenance, fetched).await
    }

    /// Reject bounded publication growth before making any new ref observable. The
    /// reservation stays held through publication; readers still need no maintenance lock.
    pub(super) async fn accept_publication(
        &self,
        lease: &WriteLease,
        maintenance: super::locks::Held,
        projected_bytes: u64,
    ) -> Result<super::locks::Held> {
        if projected_bytes > self.config.limits.max_repo_bytes {
            self.locks.condemn(lease.repo_id)?;
            drop(maintenance);
            self.delete_condemned(lease).await?;
            return Err(Error::limit("repository disk limit exceeded"));
        }
        Ok(maintenance)
    }

    /// Check transfer and publication bytes while the same reservation still excludes
    /// other growth. Reject and reclaim oversize even when the mutation itself failed.
    pub(super) async fn check_growth(
        &self,
        lease: &WriteLease,
        path: &Path,
        maintenance: super::locks::Held,
        result: Result<()>,
    ) -> Result<super::locks::Held> {
        if self.over_repo_cap(path).await? {
            self.locks.condemn(lease.repo_id)?;
            drop(maintenance);
            self.delete_condemned(lease).await?;
            return Err(Error::limit("repository disk limit exceeded"));
        }
        result?;
        Ok(maintenance)
    }

    /// Cold clone into `.clone-<id>-<nonce>`, published by renaming it into the absent
    /// repository directory. Does nothing when the clone already exists.
    pub async fn clone_repository(&self, lease: &WriteLease, repo: &Repository) -> Result<()> {
        let id = lease.require(repo)?;
        self.recover(lease).await?;
        let path = self.repo_path(id);
        if layout::is_directory(&path).await? {
            return Ok(());
        }
        let cloned = self.clone_absent(lease, repo, path).await;
        if let Err(error) = &cloned {
            self.record_clone_failure(id, error);
        }
        cloned
    }

    async fn clone_absent(
        &self,
        lease: &WriteLease,
        repo: &Repository,
        path: std::path::PathBuf,
    ) -> Result<()> {
        let id = lease.repo_id;
        let heads = self.head_inventory(repo).await?;
        let maintenance = self
            .locks
            .maintenance_within(self.config.limits.fetch_timeout)
            .await?;
        self.reserve(id, &maintenance).await?;
        let stage = layout::create_stage(&self.config.cache_root, id).await?;
        let files = [lease.write.file(), maintenance.file()];
        let staged = self.fill_stage(&files, repo, &stage, &heads).await;
        if let Err(error) = staged {
            // Nothing will be published, so other admissions needn't wait for the cleanup.
            // The write lock keeps the stage from the sweep until it is gone. Git has been
            // reaped; a cancelled clone leaves the stage to the next writer.
            drop(maintenance);
            layout::remove_tree(stage, lease.write.clone()).await?;
            return Err(error);
        }
        // Maintenance stays held until the rename: the reservation above only counted this
        // clone's slot and bytes while no other writer could admit itself, and no quota scan
        // may see the stage half-renamed. Readers of an absent directory let go at once, so
        // the read-lock wait under maintenance is short and bounded.
        let exclusive = self
            .locks
            .read_exclusive_within(id, Duration::from_millis(policy::COLD_PUBLISH_WAIT_MILLIS))
            .await?;
        let Some(_exclusive) = exclusive else {
            drop(maintenance);
            eprintln!(
                "harnx-review discarded the finished clone of repository {id}: readers held \
                 it past the {} ms publish wait",
                policy::COLD_PUBLISH_WAIT_MILLIS
            );
            // Still contention, whatever the cleanup does: a stage left behind is removed by
            // the next writer's recovery.
            let _ = layout::remove_tree(stage, lease.write.clone()).await;
            return Err(super::locks::busy());
        };
        layout::publish_stage(stage, path).await?;
        drop(maintenance);
        Ok(())
    }

    async fn fill_stage(
        &self,
        files: &[&std::fs::File],
        repo: &Repository,
        stage: &Path,
        heads: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        let local = Supervision {
            locks: files,
            timeout: self.config.limits.git_timeout,
        };
        let stage_arg = stage.to_str().ok_or_else(Error::internal)?;
        self.git
            .run_held(
                None,
                &["init", "--bare", "--template=", stage_arg],
                None,
                None,
                None,
                &local,
            )
            .await?
            .checked()?;
        let tips = super::heads::tips(heads);
        let transfer = Supervision {
            locks: files,
            timeout: self.config.limits.fetch_timeout,
        };
        self.fetch(stage, repo, &tips, Some(&transfer)).await?;
        if self.over_repo_cap(stage).await? {
            return Err(Error::limit("repository disk limit exceeded"));
        }
        self.publish_heads(stage, heads, &tips, Some(&local))
            .await?;
        let binding = Binding {
            provenance: ObjectProvenance::VerifiedGithubHeads,
            repo_id: repo.id,
            last_used: now(),
            last_fetch: now(),
            inventory_generation: 1,
            publishing: false,
        };
        layout::write_binding(stage, &binding).await?;
        layout::touch_used(stage).await?;
        if self.over_repo_cap(stage).await? {
            return Err(Error::limit("repository disk limit exceeded"));
        }
        Ok(())
    }
}

impl WriteLease {
    pub(super) fn require(&self, repo: &Repository) -> Result<u64> {
        if self.repo_id != repo.id {
            return Err(Error::forbidden());
        }
        Ok(self.repo_id)
    }

    pub(super) fn file(&self) -> &std::fs::File {
        self.write.file()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exercise reopen itself, not a prepare error that returns before the handoff.
    #[tokio::test]
    async fn busy_reopen_returns_preparing_without_waiting_for_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let cache = super::super::disk::tests::cache_with(
            &dir.path().join("cache"),
            crate::config::Limits::default(),
        )
        .await;
        let path = cache.repo_path(42);
        std::fs::create_dir(&path).unwrap();
        layout::write_binding(
            &path,
            &Binding {
                provenance: ObjectProvenance::VerifiedGithubHeads,
                repo_id: 42,
                last_used: now(),
                last_fetch: now(),
                inventory_generation: 1,
                publishing: false,
            },
        )
        .await
        .unwrap();
        let mut handle = CacheHandle {
            entry: cache.entry(42).unwrap(),
            lease: None,
            _local_guard: None,
            path,
            local: false,
            mapping: None,
            repo_id: 42,
        };
        let cleanup = cache.locks.try_read_exclusive(42).unwrap().unwrap();
        let error = tokio::time::timeout(Duration::from_secs(1), cache.reopen(&mut handle))
            .await
            .expect("reopen waited for cleanup instead of returning preparing")
            .unwrap_err();
        assert_eq!(error.code, "preparing");
        assert!(handle.lease.is_none());
        // Cleanup still excludes readers at return. Releasing it makes the same reopen ready.
        assert!(cache.locks.try_read(42).unwrap().is_none());
        drop(cleanup);
        cache.reopen(&mut handle).await.unwrap();
        assert!(handle.lease.is_some());
    }
}
