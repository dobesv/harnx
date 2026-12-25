// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::model::Source;

use super::memo::CommittedKey;
use crate::{
    auth::RepoAccess,
    cache::{CacheHandle, TRACKING},
    diff,
    error::{Error, Result},
    model::{
        is_oid, validate_branch_label, BranchContext, CompareRequest, Comparison, Snapshot,
        WorktreePin,
    },
    Service,
};

impl Service {
    /// `authorized_repo_id` is supplied by T2's independent user authorization, not request JSON.
    /// The service runs the backend authorization itself; prefer `compare_with` when the gate's
    /// proof is in hand.
    pub async fn compare(
        &self,
        request: CompareRequest,
        authorized_repo_id: u64,
    ) -> Result<Comparison> {
        // Boxed so this wrapper doesn't add a second copy of the large comparison future to the
        // stack; debug builds on Windows overflowed the 2 MiB test-thread stack without it.
        Box::pin(self.compare_with(request, RepoAccess::Checked(authorized_repo_id))).await
    }

    /// Like `compare`, reusing the gate's backend authorization when `access` carries a proof.
    pub async fn compare_with(
        &self,
        request: CompareRequest,
        access: RepoAccess<'_>,
    ) -> Result<Comparison> {
        request.validate()?;
        // A pinned id other than the authorized one is refused before any backend probe, so the
        // caller sees 403 rather than whatever GitHub answers for the name.
        if request.repo_id.is_some_and(|id| id != access.repo_id()) {
            return Err(Error::forbidden());
        }
        let repo = self
            .backend_repository(access, &request.repo, &request.head)
            .await?;
        if repo.id != access.repo_id() {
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
        if !handle.local && snapshot.worktree.is_none() {
            // pin_comparison verified merge_base_sha against `merge-base --all` on this managed
            // clone, so the listing is the one a later file request would compute.
            self.committed.record(
                CommittedKey::new(snapshot.repo.id, &snapshot),
                files.clone().into(),
            );
        }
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
        let inferred =
            if request.head_label.is_none() && is_oid(&request.head) && snapshot.worktree.is_none()
            {
                // A review linked by commit id carries no head label. When exactly one tracking
                // branch sits on the pinned commit, treat the review as that branch's so the page
                // can offer its pull request. Symbolic refs, the base label and the default
                // branch don't count, and a name that isn't a valid label skips inference. The
                // listing already proved the tip equals the pin.
                self.inferred_head(snapshot, base.as_deref(), handle).await
            } else {
                None
            };
        let (head, remote_head_matches_pin) = match inferred {
            Some(head) => (Some(head), true),
            None => {
                let head = request.head_label.or_else(|| {
                    (!is_oid(&request.head) && request.head != "WORKTREE").then_some(request.head)
                });
                let matches = match head.as_ref().filter(|_| snapshot.worktree.is_none()) {
                    Some(head) => {
                        self.git
                            .resolve(&handle.path, &format!("{TRACKING}{head}"))
                            .await?
                            .as_deref()
                            == Some(&snapshot.head_sha)
                    }
                    None => false,
                };
                (head, matches)
            }
        };
        Ok(BranchContext {
            base,
            head,
            remote_head_matches_pin,
        })
    }

    /// The one tracking branch whose tip is the pinned head, other than the base and default
    /// branches. Like the `remote_head_matches_pin` resolve, this reads whatever refs the cache
    /// holds now, without the publish seqlock; a listing failure only skips inference.
    async fn inferred_head(
        &self,
        snapshot: &Snapshot,
        base: Option<&str>,
        handle: &CacheHandle,
    ) -> Option<String> {
        let points_at = format!("--points-at={}", snapshot.head_sha);
        let listing = self
            .git
            .run(
                Some(&handle.path),
                &[
                    "for-each-ref",
                    &points_at,
                    "--format=%(refname)%09%(symref)",
                    TRACKING,
                ],
                None,
                None,
            )
            .await
            .and_then(|output| output.checked())
            .and_then(|output| output.text().map(str::to_owned));
        let excluded = [base, Some(snapshot.repo.default_branch.as_str())];
        unique_branch(listing, &excluded)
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

/// Returns the branch name when a `for-each-ref` listing of `<refname>\t<symref>` lines holds
/// exactly one non-symbolic tracking ref outside `excluded`, and that name is a valid branch
/// label. Invalid names still count, so they make the listing ambiguous rather than letting
/// another branch win. A failed listing is logged and yields `None`.
fn unique_branch(listing: Result<String>, excluded: &[Option<&str>]) -> Option<String> {
    let listing = match listing {
        Ok(listing) => listing,
        Err(error) => {
            eprintln!(
                "harnx-review: head branch inference skipped: {}",
                error.message
            );
            return None;
        }
    };
    let mut branches = listing.lines().filter_map(|line| {
        let (reference, symbolic) = line.split_once('\t')?;
        let branch = reference.strip_prefix(TRACKING)?;
        (symbolic.is_empty() && !excluded.contains(&Some(branch))).then_some(branch)
    });
    let branch = branches.next()?;
    if branches.next().is_some() || validate_branch_label(branch).is_err() {
        return None;
    }
    Some(branch.to_owned())
}

#[cfg(test)]
mod tests {
    use super::unique_branch;
    use crate::error::Error;

    fn pick(listing: &str, excluded: &[Option<&str>]) -> Option<String> {
        unique_branch(Ok(listing.to_owned()), excluded)
    }

    #[test]
    fn picks_only_a_single_non_symbolic_unexcluded_branch() {
        let topic = "refs/remotes/origin/topic/a\t\n";
        assert_eq!(pick(topic, &[None]).as_deref(), Some("topic/a"));
        let with_head = format!("refs/remotes/origin/HEAD\trefs/remotes/origin/topic/a\n{topic}");
        assert_eq!(
            pick(&with_head, &[Some("main")]).as_deref(),
            Some("topic/a")
        );
        let two = format!("{topic}refs/remotes/origin/topic/b\t\n");
        assert_eq!(pick(&two, &[None]), None);
        let defaults = format!("{topic}refs/remotes/origin/main\t\nrefs/remotes/origin/dev\t\n");
        assert_eq!(
            pick(&defaults, &[Some("dev"), Some("main")]).as_deref(),
            Some("topic/a")
        );
        assert_eq!(
            pick("refs/remotes/origin/main\t\n", &[None, Some("main")]),
            None
        );
        assert_eq!(pick("", &[None]), None);
    }

    #[test]
    fn a_name_the_compare_api_rejects_as_a_label_is_never_inferred() {
        let oid = "a".repeat(40);
        assert_eq!(pick("refs/remotes/origin/WORKTREE\t\n", &[None]), None);
        assert_eq!(
            pick(&format!("refs/remotes/origin/{oid}\t\n"), &[None]),
            None
        );
        let mixed = "refs/remotes/origin/WORKTREE\t\nrefs/remotes/origin/topic/a\t\n";
        assert_eq!(pick(mixed, &[None]), None);
    }

    #[test]
    fn a_failed_listing_skips_inference() {
        assert_eq!(unique_branch(Err(Error::internal()), &[None]), None);
    }
}
