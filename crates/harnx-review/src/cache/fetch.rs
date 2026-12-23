// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reads that may need a mutation, and the writer jobs behind them.
//!
//! A request holding a read lease never waits for a writer: it gives the lease up, starts or
//! joins a detached writer job (`jobs.rs`), then takes the lease back and revalidates
//! (`hand_off`/`reopen`).
//! A refresh due only for freshness serves the current clone rather than answer `preparing`.

use super::{
    disk::is_permanent_capacity,
    jobs::{settled, Started, Work},
    now, Binding, Cache, CacheHandle, WriteLease,
};
use crate::{
    error::{Error, Result},
    git::Supervision,
    github::RepoContext,
    model::Repository,
    policy,
};
use std::path::Path;
use std::sync::atomic::Ordering;

const TRACKING: &str = "refs/remotes/origin/";

impl Cache {
    /// Refreshes branch heads when due (or `force`). Managed refreshes fetch in place; readers
    /// in other processes keep serving published commits meanwhile. A refresh that is only
    /// due for freshness never fails the request for being slow or for lack of room in the
    /// root: past `prepare_wait`, while a recent refresh failure is backing off, or when
    /// unbound directories fill the cache, the current clone is served. A slow job carries on.
    // qual:allow(iosp) — the freshness check, the handoff and taking the lease back are one handoff sequence; the read lease must be released before waiting.
    pub async fn refresh(
        &self,
        handle: &mut CacheHandle,
        repo: &Repository,
        force: bool,
    ) -> Result<()> {
        handle.require_repository(repo)?;
        if handle.local {
            return self.refresh_local(handle, repo, force).await;
        }
        let binding = Self::binding(&handle.path).await?;
        if !force && !binding.publishing && self.fresh(&binding) {
            return Ok(());
        }
        let work = Work::Refresh {
            force,
            seen: Some(completed(&binding)),
        };
        if force {
            Self::hand_off(handle);
            self.prepare(repo, work).await?;
            return self.reopen(handle).await;
        }
        // Only the request that starts a freshness refresh waits for it, and not for long.
        // Joiners, a busy writer or a refresh failure still backing off serve what's there.
        let Ok(Started::New(outcome)) = self.start(repo, work) else {
            return Ok(());
        };
        Self::hand_off(handle);
        let deadline = std::time::Instant::now() + self.config.limits.prepare_wait;
        let refreshed = match settled(outcome, deadline).await {
            Err(error) if error.code == "preparing" || is_permanent_capacity(&error) => Ok(()),
            refreshed => refreshed,
        };
        let reopened = self.reopen(handle).await;
        refreshed.and(reopened)
    }

    /// Writer job: refresh the inventory in place. With `seen`, a refresh another writer
    /// completed since that generation was read counts as this one.
    // qual:allow(iosp) — recovery, the joined-refresh check and the fetch must all run under the one write lease, in that order.
    pub async fn refresh_repository(
        &self,
        lease: &WriteLease,
        repo: &Repository,
        force: bool,
        seen: Option<u64>,
    ) -> Result<()> {
        let id = lease.require(repo)?;
        self.recover(lease).await?;
        let path = self.repo_path(id);
        if !super::layout::is_directory(&path).await? {
            return self.clone_repository(lease, repo).await;
        }
        let binding = Self::binding(&path).await?;
        if binding.repo_id != id {
            return Err(Error::forbidden());
        }
        if !binding.publishing {
            let joined = seen.is_some_and(|seen| seen != binding.inventory_generation);
            if joined || !force && self.fresh(&binding) {
                return Ok(());
            }
        }
        self.refresh_heads(lease, repo, &path, binding).await
    }

    /// Fetch objects, then publish refs inside the binding's seqlock.
    async fn refresh_heads(
        &self,
        lease: &WriteLease,
        repo: &Repository,
        path: &Path,
        binding: Binding,
    ) -> Result<()> {
        // Identity/permission failures do not disturb the current clone.
        let heads = self.head_inventory(repo).await?;
        let tips = super::heads::tips(&heads);
        let maintenance = self.grow(lease, repo, path, &tips).await?;
        // Freeze these values before admission so the eventual binding cannot grow later.
        let published = Binding {
            inventory_generation: binding
                .inventory_generation
                .checked_add(1)
                .ok_or_else(Error::internal)?,
            publishing: false,
            last_used: now(),
            last_fetch: now(),
            ..binding
        };
        let references: Vec<_> = heads
            .keys()
            .map(|branch| format!("{}{branch}", super::publication::TRACKING))
            .chain(
                tips.iter()
                    .map(|oid| format!("{}{oid}", super::publication::PUBLISHED)),
            )
            .collect();
        let projected = self
            .publication_size(path, &references, Some(&published))
            .await?;
        let maintenance = self
            .accept_publication(lease, maintenance, projected)
            .await?;
        let files = [lease.file(), maintenance.file()];
        let supervision = Supervision {
            locks: &files,
            timeout: self.config.limits.git_timeout,
        };
        let published = self
            .publish_inventory(path, &heads, &tips, &published, &supervision)
            .await;
        self.check_growth(lease, path, maintenance, published)
            .await
            .map(drop)
    }

    async fn publish_inventory(
        &self,
        path: &Path,
        heads: &std::collections::BTreeMap<String, String>,
        tips: &[&str],
        published: &Binding,
        supervision: &Supervision<'_>,
    ) -> Result<()> {
        let publishing = Binding {
            publishing: true,
            ..published.clone()
        };
        super::layout::write_binding(path, &publishing).await?;
        self.publish_heads(path, heads, tips, Some(supervision))
            .await?;
        super::layout::write_binding(path, published).await
    }

    async fn refresh_local(
        &self,
        handle: &mut CacheHandle,
        repo: &Repository,
        force: bool,
    ) -> Result<()> {
        let last = handle.entry.last_fetch.load(Ordering::Relaxed);
        if !force && now().saturating_sub(last) < self.config.limits.fetch_interval.as_secs() {
            return Ok(());
        }
        let heads = self.head_inventory(repo).await?;
        let tips = super::heads::tips(&heads);
        self.fetch(&handle.path, repo, &tips, None).await?;
        self.publish_heads(&handle.path, &heads, &tips, None)
            .await?;
        handle.entry.last_fetch.store(now(), Ordering::Relaxed);
        Ok(())
    }

    fn fresh(&self, binding: &Binding) -> bool {
        now().saturating_sub(binding.last_fetch) < self.config.limits.fetch_interval.as_secs()
    }

    /// Resolves a branch name. In a managed clone the tracking OID counts only when it is
    /// reachable from the published roots, read inside the binding's seqlock: a missing branch
    /// is `ref_unavailable` only after a stable, recent, completed inventory.
    // qual:allow(iosp) — the seqlock read (generation, lookup, generation again) and the refresh fallback must share one scope to decide ref_unavailable.
    pub async fn branch_tip(
        &self,
        handle: &mut CacheHandle,
        repo: &Repository,
        branch: &str,
    ) -> Result<String> {
        handle.require_repository(repo)?;
        let tracking = format!("{TRACKING}{branch}");
        if handle.local {
            return self.local_branch_tip(handle, repo, branch, &tracking).await;
        }
        // The generation before this request's own refresh: any later completed publication
        // is an inventory taken after the request arrived, so a branch it lacks is missing.
        let mut asked: Option<u64> = None;
        for attempt in 0..=policy::CACHE_ACQUIRE_ATTEMPTS {
            let before = Self::binding(&handle.path).await?;
            if !before.publishing {
                let oid = self.git.resolve(&handle.path, &tracking).await?;
                let after = Self::binding(&handle.path).await?;
                if after.inventory_generation == before.inventory_generation && !after.publishing {
                    match oid {
                        Some(oid) if self.was_published(&handle.path, &oid).await? => {
                            return Ok(oid)
                        }
                        None if self.fresh(&after)
                            || asked.is_some_and(|seen| after.inventory_generation > seen) =>
                        {
                            return Err(missing_branch())
                        }
                        _ => (),
                    }
                }
            }
            if attempt == policy::CACHE_ACQUIRE_ATTEMPTS {
                break;
            }
            asked.get_or_insert(completed(&before));
            Self::hand_off(handle);
            let work = Work::Refresh {
                force: true,
                seen: Some(completed(&before)),
            };
            self.prepare(repo, work).await?;
            self.reopen(handle).await?;
        }
        // Publications kept moving under us: transient, so the client retries rather than
        // treating the snapshot as gone.
        Err(Error::preparing())
    }

    async fn local_branch_tip(
        &self,
        handle: &mut CacheHandle,
        repo: &Repository,
        branch: &str,
        tracking: &str,
    ) -> Result<String> {
        let local = format!("refs/heads/{branch}");
        for reference in [local.as_str(), tracking] {
            if let Some(oid) = self.git.resolve(&handle.path, reference).await? {
                return Ok(oid);
            }
        }
        self.refresh(handle, repo, true).await?;
        self.git
            .resolve(&handle.path, tracking)
            .await?
            .ok_or_else(missing_branch)
    }

    pub(super) async fn fetch(
        &self,
        path: &Path,
        repo: &Repository,
        refs: &[&str],
        supervision: Option<&Supervision<'_>>,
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
                    supervision.is_some(),
                    supervision,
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
}

/// The last generation a reader saw completed. While `publishing`, the binding already
/// carries the generation being published, so a reader that joins that publication counts
/// its completion as the refresh it asked for.
fn completed(binding: &Binding) -> u64 {
    binding
        .inventory_generation
        .saturating_sub(u64::from(binding.publishing))
}

fn missing_branch() -> Error {
    Error::new(
        axum::http::StatusCode::NOT_FOUND,
        "ref_unavailable",
        "branch not found after authoritative fetch",
    )
}

pub(super) fn unavailable_for_missing_ref(error: Error) -> Error {
    if error.code == "ref_unavailable" {
        Error::unavailable()
    } else {
        error
    }
}

pub(super) fn unavailable_for_git_failure(error: Error) -> Error {
    if error.code == "git_failed" {
        Error::unavailable()
    } else {
        error
    }
}

impl CacheHandle {
    pub(super) fn require_repository(&self, repo: &Repository) -> Result<()> {
        if self.repo_id != repo.id {
            return Err(Error::forbidden());
        }
        Ok(())
    }
}
