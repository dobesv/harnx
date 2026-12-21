// SPDX-License-Identifier: MIT OR Apache-2.0

//! The parts of GitHub's REST responses the watcher reads. Unknown fields are ignored.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Actor {
    pub login: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Head {
    pub sha: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repository {
    pub id: u64,
    pub name: String,
    pub owner: Actor,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Base {
    pub repo: Repository,
}

/// `GET /repos/{owner}/{repo}/pulls/{number}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequest {
    pub number: u64,
    pub html_url: String,
    /// `open` or `closed`.
    pub state: String,
    #[serde(default)]
    pub merged: Option<bool>,
    #[serde(default)]
    pub merged_at: Option<String>,
    #[serde(default)]
    pub updated_at: String,
    /// `null` while GitHub computes it.
    #[serde(default)]
    pub mergeable: Option<bool>,
    pub head: Head,
    #[serde(default)]
    pub base: Option<Base>,
}

impl PullRequest {
    pub fn is_closed(&self) -> bool {
        self.state == "closed"
    }

    pub fn is_merged(&self) -> bool {
        self.is_closed() && (self.merged.unwrap_or(false) || self.merged_at.is_some())
    }
}

/// The GitHub App behind a comment or review (`performed_via_github_app`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubApp {
    pub id: u64,
}

/// `GET /user`: the login a token authenticates as.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthenticatedUser {
    pub login: String,
}

/// `GET /repos/{owner}/{repo}/issues/{number}/comments`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueComment {
    pub id: u64,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub user: Option<Actor>,
    /// The App whose installation token posted it, set by GitHub.
    #[serde(default)]
    pub performed_via_github_app: Option<GithubApp>,
    #[serde(default)]
    pub updated_at: String,
}

/// `GET /repos/{owner}/{repo}/pulls/{number}/comments`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewComment {
    pub id: u64,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub user: Option<Actor>,
    /// The App whose installation token posted it, set by GitHub.
    #[serde(default)]
    pub performed_via_github_app: Option<GithubApp>,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub line: Option<u64>,
}

/// `GET /repos/{owner}/{repo}/pulls/{number}/reviews`. Reviews have no `updated_at`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub id: u64,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub user: Option<Actor>,
    /// The App whose installation token posted it, set by GitHub.
    #[serde(default)]
    pub performed_via_github_app: Option<GithubApp>,
    /// `PENDING` until submitted.
    pub state: String,
}

/// One entry of `GET /repos/{owner}/{repo}/commits/{sha}/check-runs?filter=all`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRun {
    pub id: u64,
    pub name: String,
    pub status: String,
    #[serde(default)]
    pub conclusion: Option<String>,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub details_url: Option<String>,
}

/// One entry of `GET /repos/{owner}/{repo}/commits/{sha}/statuses`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitStatus {
    pub id: u64,
    pub context: String,
    pub state: String,
    #[serde(default)]
    pub target_url: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// Everything one poll read. A list is `None` only when the pull request is closed and
/// that list couldn't be read; an open pull request's snapshot always has every list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub pull: PullRequest,
    pub check_runs: Option<Vec<CheckRun>>,
    pub statuses: Option<Vec<CommitStatus>>,
    pub issue_comments: Option<Vec<IssueComment>>,
    pub review_comments: Option<Vec<ReviewComment>>,
    pub reviews: Option<Vec<Review>>,
}

impl Snapshot {
    /// Every list was read.
    pub fn is_complete(&self) -> bool {
        self.check_runs.is_some()
            && self.statuses.is_some()
            && self.issue_comments.is_some()
            && self.review_comments.is_some()
            && self.reviews.is_some()
    }
}
