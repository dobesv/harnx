// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a delivery is about, and which stored watches that covers.

use harnx_blob_store::pr_watches::{BranchTarget, PrWatch};

/// A pull request a delivery concerns, as far as the payload identifies it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// Pull request `number` in `owner/repo`: matches watches bound to it.
    PrNumber {
        owner: String,
        repo: String,
        number: u64,
    },
    /// A pull request from `head_owner:branch` into `base`: matches branch watches
    /// still waiting for their pull request.
    PrHead {
        owner: String,
        repo: String,
        head_owner: String,
        branch: String,
        base: String,
    },
}

impl Target {
    /// Whether `watch` is one this target should wake. Owners and repository names
    /// compare case-insensitively, as GitHub treats them.
    pub fn matches(&self, watch: &PrWatch) -> bool {
        match self {
            Self::PrNumber {
                owner,
                repo,
                number,
            } => same_repo(watch, owner, repo) && watch.number == Some(*number),
            Self::PrHead {
                owner,
                repo,
                head_owner,
                branch,
                base,
            } => {
                same_repo(watch, owner, repo)
                    && watch.is_waiting()
                    && watch
                        .branch
                        .as_ref()
                        .is_some_and(|target| same_head(target, head_owner, branch, base))
            }
        }
    }
}

fn same_repo(watch: &PrWatch, owner: &str, repo: &str) -> bool {
    watch.owner.eq_ignore_ascii_case(owner) && watch.repo.eq_ignore_ascii_case(repo)
}

fn same_head(target: &BranchTarget, head_owner: &str, branch: &str, base: &str) -> bool {
    target.head_owner.eq_ignore_ascii_case(head_owner)
        && target.branch == branch
        && target.base.as_deref().is_none_or(|wanted| wanted == base)
}
