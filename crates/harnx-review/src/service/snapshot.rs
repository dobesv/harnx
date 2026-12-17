// SPDX-License-Identifier: MIT OR Apache-2.0

use super::memo::CommittedKey;
use std::sync::Arc;

use crate::{
    auth::RepoAccess,
    cache::CacheHandle,
    diff,
    error::{Error, Result},
    model::{FileContent, FileEntry, FileRequest, Quote, Side, Snapshot},
    Service,
};

impl Service {
    /// The service runs the backend authorization itself; prefer `file_with` when the gate's
    /// proof is in hand.
    pub async fn file(&self, request: FileRequest, authorized_repo_id: u64) -> Result<FileContent> {
        // Boxed for the same stack reason as `compare`.
        Box::pin(self.file_with(request, RepoAccess::Checked(authorized_repo_id))).await
    }

    /// Like `file`, reusing the gate's backend authorization when `access` carries a proof.
    // qual:allow(iosp) — the requested file must be matched against the pinned comparison before its content is read.
    pub async fn file_with(
        &self,
        request: FileRequest,
        access: RepoAccess<'_>,
    ) -> Result<FileContent> {
        let (handle, files) = self
            .verified_snapshot_with(&request.snapshot, access)
            .await?;
        let actual = files
            .iter()
            .find(|file| {
                file.old_path == request.file.old_path && file.new_path == request.file.new_path
            })
            .ok_or_else(|| Error::invalid("file not present in pinned comparison"))?;
        // Stats/placeholder flags are recomputed under this replica's limits, never trusted as locators.
        if !actual.same_anchor(&request.file) {
            return Err(Error::invalid("file locator does not match pinned objects"));
        }
        diff::file_content(
            &self.git,
            &handle.path,
            actual,
            request.snapshot.worktree.is_some(),
            &self.cache.config().limits,
        )
        .await
    }

    /// T3 uses this before accepting a file-level anchor or server-derived line quote.
    /// The service runs the backend authorization itself; prefer `verified_snapshot_with` when
    /// the gate's proof is in hand.
    // qual:api — checked wrapper for callers without a gate proof; it authorizes exactly as before proofs existed.
    pub async fn verified_snapshot(
        &self,
        snapshot: &Snapshot,
        authorized_repo_id: u64,
    ) -> Result<(CacheHandle, Arc<Vec<FileEntry>>)> {
        // Boxed for the same stack reason as `compare`.
        Box::pin(self.verified_snapshot_with(snapshot, RepoAccess::Checked(authorized_repo_id)))
            .await
    }

    /// Like `verified_snapshot`, reusing the gate's backend authorization when `access` carries
    /// a proof. Clone acquisition, worktree checks and `ensure_commits` still run every call.
    /// The file list is shared with this replica's memo, so a hit doesn't copy it.
    // qual:allow(iosp) — authorization, pin checks and the comparison must happen under one cache handle.
    pub async fn verified_snapshot_with(
        &self,
        snapshot: &Snapshot,
        access: RepoAccess<'_>,
    ) -> Result<(CacheHandle, Arc<Vec<FileEntry>>)> {
        snapshot.validate_locator()?;
        if snapshot.repo.id != access.repo_id() {
            return Err(Error::forbidden());
        }
        let repo = self
            .backend_repository(access, &snapshot.repo.name, &snapshot.head_sha)
            .await?;
        if repo.id != snapshot.repo.id {
            return Err(Error::forbidden());
        }
        let mut handle = self
            .cache
            .acquire(&repo, snapshot.source)
            .await
            .map_err(|error| {
                if error.code == "git_failed" {
                    Error::unavailable()
                } else {
                    error
                }
            })?;
        if let Some(pin) = &snapshot.worktree {
            if handle.mapping.as_ref() != Some(&pin.mapping)
                || self.git.resolve(&handle.path, "HEAD").await?.as_ref()
                    != Some(&snapshot.head_sha)
            {
                return Err(Error::stale());
            }
        }
        self.cache
            .ensure_commits(
                &mut handle,
                &repo,
                &[
                    &snapshot.base_sha,
                    &snapshot.head_sha,
                    &snapshot.merge_base_sha,
                ],
            )
            .await?;
        let files = self.verified_files(&handle, repo.id, snapshot).await?;
        Ok((handle, files))
    }

    /// The merge-base check and pinned file list. Call only after this request's authorization
    /// and `ensure_commits` succeeded: the memo is consulted here and nowhere else (see
    /// `service::memo`).
    async fn verified_files(
        &self,
        handle: &CacheHandle,
        repo_id: u64,
        snapshot: &Snapshot,
    ) -> Result<Arc<Vec<FileEntry>>> {
        let memo = (!handle.local && snapshot.worktree.is_none())
            .then(|| CommittedKey::new(repo_id, snapshot));
        if let Some(files) = memo.as_ref().and_then(|key| self.committed.lookup(key)) {
            return Ok(files);
        }
        if !self
            .merge_bases(handle, &snapshot.base_sha, &snapshot.head_sha)
            .await?
            .contains(&snapshot.merge_base_sha)
        {
            return Err(Error::invalid("snapshot merge base does not match commits"));
        }
        let files: Arc<Vec<FileEntry>> = self.pinned_files(handle, snapshot).await?.into();
        if let Some(key) = memo {
            self.committed.record(key, files.clone());
        }
        Ok(files)
    }

    async fn pinned_files(
        &self,
        handle: &CacheHandle,
        snapshot: &Snapshot,
    ) -> Result<Vec<FileEntry>> {
        if let Some(pin) = &snapshot.worktree {
            let current = diff::worktree(
                &self.git,
                &handle.path,
                &snapshot.head_sha,
                &self.cache.config().limits,
            )
            .await?;
            if current.fingerprint != pin.fingerprint {
                return Err(Error::stale());
            }
            diff::worktree_files(
                &self.git,
                &handle.path,
                &snapshot.merge_base_sha,
                &current,
                &self.cache.config().limits,
            )
            .await
        } else {
            diff::committed_files(
                &self.git,
                &handle.path,
                &snapshot.merge_base_sha,
                &snapshot.head_sha,
                &self.cache.config().limits,
            )
            .await
        }
    }

    pub async fn quote(
        &self,
        request: FileRequest,
        authorized_repo_id: u64,
        side: Side,
        start: u32,
        end: u32,
    ) -> Result<Quote> {
        let file = self.file(request, authorized_repo_id).await?;
        diff::quote(&file, side, start, end)
    }
}
