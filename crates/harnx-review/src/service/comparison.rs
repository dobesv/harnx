// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::model::Source;

use crate::{
    cache::CacheHandle,
    diff,
    error::{Error, Result},
    model::{is_oid, BranchContext, CompareRequest, Comparison, Snapshot, WorktreePin},
    Service,
};

impl Service {
    /// `authorized_repo_id` is supplied by T2's independent user authorization, not request JSON.
    pub async fn compare(
        &self,
        request: CompareRequest,
        authorized_repo_id: u64,
    ) -> Result<Comparison> {
        request.validate()?;
        let repo = self
            .github
            .authorize(&request.repo, Some(&request.head))
            .await?;
        if repo.id != authorized_repo_id || request.repo_id.is_some_and(|id| id != repo.id) {
            return Err(Error::forbidden());
        }
        let mut handle = self.cache.acquire(&repo, request.source).await?;
        if !handle.local {
            self.cache.refresh(&mut handle, &repo, false).await?;
        }
        let (mut snapshot, base_label) = self.pin_comparison(&request, repo, &mut handle).await?;
        let files = self
            .comparison_files(&handle, &mut snapshot, request.head == "WORKTREE")
            .await?;
        let branches = self
            .branch_context(request, base_label, &snapshot, &handle)
            .await?;
        let pr = self
            .github
            .pr_links(
                &snapshot.repo,
                branches.base.as_deref(),
                branches.head.as_deref(),
                branches.remote_head_matches_pin,
            )
            .await;
        let url = self.snapshot_url(&snapshot, &branches)?;
        Ok(Comparison {
            target: snapshot.review_target(),
            snapshot,
            files,
            url,
            branches,
            pr,
        })
    }

    async fn comparison_files(
        &self,
        handle: &CacheHandle,
        snapshot: &mut Snapshot,
        worktree: bool,
    ) -> Result<Vec<crate::model::FileEntry>> {
        let (files, worktree) = if worktree {
            let current = diff::worktree(
                &self.git,
                &handle.path,
                &snapshot.head_sha,
                &self.cache.config().limits,
            )
            .await?;
            let files = diff::worktree_files(
                &self.git,
                &handle.path,
                &snapshot.merge_base_sha,
                &current,
                &self.cache.config().limits,
            )
            .await?;
            let pin = WorktreePin {
                mapping: handle.mapping.clone().ok_or_else(Error::internal)?,
                fingerprint: current.fingerprint,
            };
            (files, Some(pin))
        } else {
            (
                diff::committed_files(
                    &self.git,
                    &handle.path,
                    &snapshot.merge_base_sha,
                    &snapshot.head_sha,
                    &self.cache.config().limits,
                )
                .await?,
                None,
            )
        };
        snapshot.worktree = worktree;
        Ok(files)
    }

    async fn branch_context(
        &self,
        request: CompareRequest,
        base_label: String,
        snapshot: &Snapshot,
        handle: &CacheHandle,
    ) -> Result<BranchContext> {
        let base = request
            .base_label
            .or_else(|| (!is_oid(&base_label)).then_some(base_label));
        let head = request.head_label.or_else(|| {
            (!is_oid(&request.head) && request.head != "WORKTREE").then_some(request.head)
        });
        let remote_head_matches_pin =
            if let Some(head) = head.as_ref().filter(|_| snapshot.worktree.is_none()) {
                self.git
                    .resolve(&handle.path, &format!("refs/remotes/origin/{head}"))
                    .await?
                    .as_deref()
                    == Some(&snapshot.head_sha)
            } else {
                false
            };
        Ok(BranchContext {
            base,
            head,
            remote_head_matches_pin,
        })
    }

    pub fn snapshot_url(&self, snapshot: &Snapshot, branches: &BranchContext) -> Result<String> {
        let mut url = self.cache.config().public_base.clone();
        url.path_segments_mut()
            .map_err(|_| Error::internal())?
            .pop_if_empty()
            .extend([
                snapshot.repo.name.owner.as_str(),
                snapshot.repo.name.name.as_str(),
                "compare",
                &format!("{}...{}", snapshot.base_sha, snapshot.head_sha),
            ]);
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("repo_id", &snapshot.repo.id.to_string());
            query.append_pair("merge_base_sha", &snapshot.merge_base_sha);
            if snapshot.source == Source::Local {
                query.append_pair("source", "local");
            }
            if let Some(base) = &branches.base {
                query.append_pair("base_label", base);
            }
            if let Some(head) = &branches.head {
                query.append_pair("head_label", head);
            }
            if snapshot.worktree.is_some() {
                query.append_pair(
                    "snapshot",
                    &serde_json::to_string(snapshot).map_err(|_| Error::internal())?,
                );
            }
        }
        Ok(url.into())
    }
}
