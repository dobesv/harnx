// SPDX-License-Identifier: MIT OR Apache-2.0

//! The GitHub reads registration makes, and the tool errors their failures become.

use crate::{
    pr_ref::{self, PrRef, PrRefError, PrTarget},
    tools::{
        fail,
        rest::{github_error, rate_limited},
        watch_target::BranchRef,
        GithubAccess,
    },
    watch::{diff::PrClosed, Fetched, Snapshot, Tick},
};
use chrono::{DateTime, Utc};
use harnx_toolset::ToolInvokeError;

pub(in crate::tools) fn pr_error(error: PrRefError) -> ToolInvokeError {
    let code = match error {
        PrRefError::NoOpenPr { .. } => "no_open_pr",
        PrRefError::SeveralOpenPrs { .. } => "several_open_prs",
        _ => "invalid_request",
    };
    fail(format!("{code}: {error}"))
}

/// A failed branch lookup, with the same codes (and resume time) as a failed read.
pub(super) fn resolve_error(
    github: &GithubAccess,
    error: PrRefError,
    now: DateTime<Utc>,
) -> ToolInvokeError {
    match error {
        PrRefError::Github(error) => github_error(github, error, now),
        other => pr_error(other),
    }
}

pub(in crate::tools) fn no_credentials() -> ToolInvokeError {
    fail("github_credentials_missing: no GitHub credentials are configured; set GITHUB_APP_ID and GITHUB_APP_PRIVATE_KEY, GH_TOKEN or GITHUB_TOKEN for the github_pr server")
}

/// A read's value, or the error the caller sees. `what` names what couldn't be read.
pub(super) fn fetched<T>(outcome: Fetched<T>, what: &str) -> Result<T, ToolInvokeError> {
    match outcome {
        Fetched::Complete(value) => Ok(value),
        Fetched::RateLimited { resume_at, .. } | Fetched::Paused { resume_at, .. } => {
            Err(rate_limited(resume_at))
        }
        Fetched::Transient(error) => Err(fail(format!("github_unavailable: {error}"))),
        Fetched::NotAccessible(error) => Err(fail(format!(
            "pr_not_accessible: the configured GitHub credentials can't read {what}: {error}"
        ))),
    }
}

pub(super) fn closed(closed: PrClosed) -> ToolInvokeError {
    fail(format!("pr_closed: {closed}; there is nothing to watch"))
}

/// The owner and name GitHub reports, so differently cased input maps to one watch.
pub(super) fn canonical(snapshot: &Snapshot, pr: &PrRef) -> (String, String) {
    snapshot.pull.base.as_ref().map_or_else(
        || (pr.owner.clone(), pr.repo.clone()),
        |base| (base.repo.owner.login.clone(), base.repo.name.clone()),
    )
}

/// Read `pr` once.
pub(super) async fn read(github: &GithubAccess, pr: &PrRef) -> Result<Snapshot, ToolInvokeError> {
    let outcome = github.fetcher.fetch(&Tick::default(), pr).await;
    fetched(outcome, "this pull request").map(|snapshot| *snapshot)
}

/// The one open pull request from `branch` (as the caller named it), for unwatching
/// a branch this session has no stored watch for.
pub(in crate::tools) async fn open_pull(
    github: &GithubAccess,
    branch: &BranchRef,
) -> Result<PrRef, ToolInvokeError> {
    let (owner, repo) = (&branch.owner, &branch.repo);
    let outcome = github
        .fetcher
        .open_pulls(&Tick::default(), owner, repo, &branch.target(owner))
        .await;
    let pulls = fetched(outcome, &format!("the pull requests of {owner}/{repo}"))?;
    branch.single(owner, repo, &pulls)
}

/// The pull request `target` names; a branch is looked up on GitHub.
pub(in crate::tools) async fn resolve(
    github: &GithubAccess,
    target: &PrTarget,
    now: DateTime<Utc>,
) -> Result<PrRef, ToolInvokeError> {
    pr_ref::resolve(&github.github, target)
        .await
        .map_err(|error| resolve_error(github, error, now))
}
