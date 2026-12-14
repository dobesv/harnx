// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::{
    cache::CacheHandle,
    diff,
    error::{Error, Result},
    model::{FileContent, FileEntry, FileRequest, Quote, Side, Snapshot},
    Service,
};

impl Service {
    pub async fn file(&self, request: FileRequest, authorized_repo_id: u64) -> Result<FileContent> {
        let (handle, files) = self
            .verified_snapshot(&request.snapshot, authorized_repo_id)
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
    pub async fn verified_snapshot(
        &self,
        snapshot: &Snapshot,
        authorized_repo_id: u64,
    ) -> Result<(CacheHandle, Vec<FileEntry>)> {
        snapshot.validate_locator()?;
        if snapshot.repo.id != authorized_repo_id {
            return Err(Error::forbidden());
        }
        let repo = self
            .github
            .authorize(&snapshot.repo.name, Some(&snapshot.head_sha))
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
        if !self
            .merge_bases(&handle, &snapshot.base_sha, &snapshot.head_sha)
            .await?
            .contains(&snapshot.merge_base_sha)
        {
            return Err(Error::invalid("snapshot merge base does not match commits"));
        }
        let files = self.pinned_files(&handle, snapshot).await?;
        Ok((handle, files))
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
