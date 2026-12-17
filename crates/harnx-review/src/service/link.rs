// SPDX-License-Identifier: MIT OR Apache-2.0

//! `reviews_link` pins its comparison from the GitHub API alone. Cloning, diffing and PR lookups
//! all wait for the first page view, so a link on a large repository answers in a few API calls.

use crate::{
    error::Result,
    model::{
        is_oid, BranchContext, CompareRequest, LinkedComparison, Repository, Snapshot, Source,
    },
    Service,
};
use std::sync::Arc;

impl Service {
    /// Resolves `request` to commits and a merge base through the GitHub API, without touching
    /// the clone cache. Names resolve as branches only (`refs/heads/<name>`): a tag that shares
    /// a missing branch's name is `ref_unavailable`, as is a missing branch, rather than
    /// `authorize`'s default-branch fallback. The merge base is GitHub's pick, which the page
    /// later checks against `merge-base --all` like any other pin.
    pub async fn pin_from_github(&self, request: CompareRequest) -> Result<LinkedComparison> {
        request.validate()?;
        let repo = self
            .github
            .authorize(&request.repo, Some(&request.head))
            .await?;
        let base_ref = request
            .base
            .clone()
            .unwrap_or_else(|| repo.default_branch.clone());
        let (base_sha, head_sha) = tokio::try_join!(
            self.branch_or_commit(&repo, &base_ref),
            self.branch_or_commit(&repo, &request.head),
        )?;
        let merge_base_sha = self
            .github
            .comparison_merge_base(&repo, &base_sha, &head_sha)
            .await?;
        let branches = BranchContext {
            base: request
                .base_label
                .or_else(|| (!is_oid(&base_ref)).then_some(base_ref)),
            head: request
                .head_label
                .or_else(|| (!is_oid(&request.head)).then(|| request.head.clone())),
            // Only feeds PR links, which the page computes on its own comparison.
            remote_head_matches_pin: false,
        };
        let snapshot = Snapshot {
            repo,
            source: Source::Github,
            base_sha,
            head_sha,
            merge_base_sha,
            worktree: None,
        };
        let url = self.snapshot_url(&snapshot, &branches)?;
        Ok(LinkedComparison {
            target: snapshot.review_target(),
            snapshot,
            url,
        })
    }

    async fn branch_or_commit(&self, repo: &Repository, reference: &str) -> Result<String> {
        if is_oid(reference) {
            self.github.verified_commit(repo, reference, None).await
        } else {
            self.github
                .verified_commit(repo, &format!("refs/heads/{reference}"), None)
                .await
        }
    }

    /// Starts the repository's cold clone (or a due head refresh) as a detached writer job, so
    /// the linked page finds it ready or in progress. Callers don't wait on it, and a failure
    /// surfaces on the page's own requests.
    pub fn kick_preparation(self: &Arc<Self>, repo: &Repository) {
        let cache = self.cache.clone();
        let repo = repo.clone();
        tokio::spawn(async move { cache.kick(&repo).await });
    }
}
