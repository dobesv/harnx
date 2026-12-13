// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::{
    cache::CacheHandle,
    error::{Error, Result},
    model::{is_oid, validate_ref, CompareRequest, Repository, Snapshot},
    Service,
};

impl Service {
    pub(super) async fn pin_comparison(
        &self,
        request: &CompareRequest,
        repo: Repository,
        handle: &mut CacheHandle,
    ) -> Result<(Snapshot, String)> {
        // Git remote HEAD is name-addressed; use the default from the ID-checked metadata.
        let base_label = request
            .base
            .clone()
            .unwrap_or_else(|| repo.default_branch.clone());
        let base_sha = self.resolve(handle, &repo, &base_label).await?;
        let head_sha = if request.head == "WORKTREE" {
            self.git
                .resolve(&handle.path, "HEAD")
                .await?
                .ok_or_else(Error::unavailable)?
        } else {
            self.resolve(handle, &repo, &request.head).await?
        };
        let merge_base_sha = if let Some(pin) = &request.merge_base_sha {
            if !self
                .merge_bases(handle, &base_sha, &head_sha)
                .await?
                .contains(pin)
            {
                return Err(Error::invalid("merge-base pin does not match comparison"));
            }
            pin.clone()
        } else {
            self.select_merge_base(handle, &repo, &base_sha, &head_sha)
                .await?
        };
        let snapshot = Snapshot {
            repo,
            source: request.source,
            base_sha,
            head_sha,
            merge_base_sha,
            worktree: None,
        };
        Ok((snapshot, base_label))
    }

    async fn resolve(
        &self,
        handle: &mut CacheHandle,
        repo: &Repository,
        reference: &str,
    ) -> Result<String> {
        validate_ref(reference)?;
        if is_oid(reference) {
            self.cache
                .ensure_commits(handle, repo, &[reference])
                .await?;
            return Ok(reference.into());
        }
        let lookup = async {
            if handle.local {
                if let Some(sha) = self
                    .git
                    .resolve(&handle.path, &format!("refs/heads/{reference}"))
                    .await?
                {
                    return Ok(Some(sha));
                }
            }
            self.git
                .resolve(&handle.path, &format!("refs/remotes/origin/{reference}"))
                .await
        }
        .await?;
        if let Some(sha) = lookup {
            return Ok(sha);
        }
        self.cache.refresh(handle, repo, true).await?;
        self.git
            .resolve(&handle.path, &format!("refs/remotes/origin/{reference}"))
            .await?
            .ok_or_else(|| {
                Error::new(
                    axum::http::StatusCode::NOT_FOUND,
                    "ref_unavailable",
                    "branch not found after authoritative fetch",
                )
            })
    }

    pub(super) async fn merge_bases(
        &self,
        handle: &CacheHandle,
        base: &str,
        head: &str,
    ) -> Result<Vec<String>> {
        let output = self
            .git
            .run(
                Some(&handle.path),
                &["merge-base", "--all", base, head],
                None,
                None,
            )
            .await?;
        if !output.success {
            return Err(Error::invalid("commits have no merge base"));
        }
        let ids: Vec<String> = output.text()?.lines().map(str::to_owned).collect();
        if ids.is_empty() || ids.iter().any(|id| !is_oid(id)) {
            return Err(Error::unavailable());
        }
        Ok(ids)
    }

    async fn select_merge_base(
        &self,
        handle: &CacheHandle,
        repo: &Repository,
        base: &str,
        head: &str,
    ) -> Result<String> {
        let candidates = self.merge_bases(handle, base, head).await?;
        if candidates.len() == 1 || handle.local {
            return Ok(candidates[0].clone());
        }
        // GitHub can choose another best ancestor in criss-cross history. Ask once, never per file.
        let selected = self.github.comparison_merge_base(repo, base, head).await?;
        if !candidates.contains(&selected) {
            return Err(Error::upstream());
        }
        Ok(selected)
    }
}
