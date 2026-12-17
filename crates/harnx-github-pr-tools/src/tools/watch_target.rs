// SPDX-License-Identifier: MIT OR Apache-2.0

//! What `watch_pull_request` and `unwatch_pull_request` name: one pull request, or a
//! branch with its head owner and optional base. The other tools name pull requests
//! through [`PrTarget`] alone; only the watch tools take `head_owner` and `base`.

use super::{fail, register::pr_error};
use crate::{
    pr_ref::{valid_name, PrArgs, PrRef, PrTarget},
    watch::OpenPull,
};
use harnx_blob_store::pr_watches::{BranchTarget, PrWatch};
use harnx_toolset::ToolInvokeError;

/// Base branches are refs, like head branches.
const MAX_BASE_BYTES: usize = 255;

/// A watch target as the caller named it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WatchTarget {
    Pr(PrRef),
    Branch(BranchRef),
}

/// A branch as the caller named it: `owner/repo` as given (not yet canonical), and
/// the head owner only when given (as `head_owner` or a `FORK:` prefix).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BranchRef {
    pub owner: String,
    pub repo: String,
    pub head_owner: Option<String>,
    pub branch: String,
    pub base: Option<String>,
}

fn invalid(message: &str) -> ToolInvokeError {
    fail(format!("invalid_request: {message}"))
}

impl WatchTarget {
    /// The target `pr` names, refined by `head_owner` and `base`, which only go with
    /// a branch.
    pub fn from_args(
        pr: PrArgs<'_>,
        head_owner: Option<&str>,
        base: Option<&str>,
    ) -> Result<Self, ToolInvokeError> {
        if pr.branch.is_none() && (head_owner.is_some() || base.is_some()) {
            return Err(invalid("head_owner and base only go with repo and branch"));
        }
        match PrTarget::from_args(pr).map_err(pr_error)? {
            PrTarget::Pr(pr) => Ok(Self::Pr(pr)),
            PrTarget::Branch {
                owner,
                repo,
                branch,
            } => BranchRef::new(owner, repo, &branch, head_owner, base).map(Self::Branch),
        }
    }
}

impl BranchRef {
    fn new(
        owner: String,
        repo: String,
        branch: &str,
        head_owner: Option<&str>,
        base: Option<&str>,
    ) -> Result<Self, ToolInvokeError> {
        let (prefix, branch) = match branch.split_once(':') {
            Some((prefix, branch)) => (Some(prefix), branch),
            None => (None, branch),
        };
        if branch.is_empty() {
            return Err(invalid("branch must name a branch after its FORK: prefix"));
        }
        let head_owner = head_owner.map(str::trim);
        let head_owner = match (prefix, head_owner) {
            (Some(prefix), Some(given)) if !prefix.eq_ignore_ascii_case(given) => {
                return Err(invalid(&format!(
                    "branch names fork {prefix} but head_owner is {given}; pass the fork once"
                )))
            }
            (prefix, given) => prefix.or(given),
        };
        if head_owner.is_some_and(|owner| !valid_name(owner)) {
            return Err(invalid(
                "head_owner must be a GitHub user or organization name",
            ));
        }
        let base = base.map(str::trim);
        if base.is_some_and(|base| {
            base.is_empty() || base.len() > MAX_BASE_BYTES || base.chars().any(char::is_control)
        }) {
            return Err(invalid("base must be a non-empty branch name"));
        }
        Ok(Self {
            owner,
            repo,
            head_owner: head_owner.map(str::to_owned),
            branch: branch.to_owned(),
            base: base.map(str::to_owned),
        })
    }

    /// The stored target in `owner`'s repository: the head owner defaults to the
    /// repository owner.
    pub fn target(&self, owner: &str) -> BranchTarget {
        BranchTarget {
            head_owner: self.head_owner.clone().unwrap_or_else(|| owner.to_owned()),
            branch: self.branch.clone(),
            base: self.base.clone(),
        }
    }

    /// `owner/repo@head_owner:branch`, as the caller named it.
    pub fn label(&self) -> String {
        let head = self.head_owner.as_deref().unwrap_or(&self.owner);
        format!("{}/{}@{head}:{}", self.owner, self.repo, self.branch)
    }

    /// Whether `watch` is a watch of this branch: repository and head owner compared
    /// case-insensitively, the branch exactly, and the base only when one was given
    /// (without it, every base variant matches).
    pub fn matches(&self, watch: &PrWatch) -> bool {
        let Some(stored) = &watch.branch else {
            return false;
        };
        let head = self.head_owner.as_deref().unwrap_or(&self.owner);
        watch.owner.eq_ignore_ascii_case(&self.owner)
            && watch.repo.eq_ignore_ascii_case(&self.repo)
            && stored.head_owner.eq_ignore_ascii_case(head)
            && stored.branch == self.branch
            && self
                .base
                .as_ref()
                .is_none_or(|base| stored.base.as_ref() == Some(base))
    }

    /// The one pull request a lookup found, or why there isn't exactly one.
    pub fn single(
        &self,
        owner: &str,
        repo: &str,
        pulls: &[OpenPull],
    ) -> Result<PrRef, ToolInvokeError> {
        match pulls {
            [] => Err(fail(format!(
                "no_open_pr: no open pull request from {} in {owner}/{repo}{}",
                self.head(owner),
                self.base_suffix()
            ))),
            [pull] => Ok(PrRef {
                owner: owner.to_owned(),
                repo: repo.to_owned(),
                number: pull.number,
            }),
            several => Err(several_open(&self.head(owner), owner, repo, several)),
        }
    }

    fn head(&self, owner: &str) -> String {
        let target = self.target(owner);
        format!("{}:{}", target.head_owner, target.branch)
    }

    fn base_suffix(&self) -> String {
        self.base
            .as_ref()
            .map(|base| format!(" into {base}"))
            .unwrap_or_default()
    }
}

/// `several_open_prs`, listing the pull requests found.
pub(super) fn several_open(
    head: &str,
    owner: &str,
    repo: &str,
    pulls: &[OpenPull],
) -> ToolInvokeError {
    let prs = pulls
        .iter()
        .map(|pull| format!("#{} {}", pull.number, pull.html_url))
        .collect::<Vec<_>>()
        .join(", ");
    fail(format!(
        "several_open_prs: {head} has several open pull requests in {owner}/{repo} ({prs}); pass pr_url, or base to pick one by the branch it merges into"
    ))
}

#[cfg(test)]
mod tests;
