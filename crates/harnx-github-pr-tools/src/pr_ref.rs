// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which pull request a tool call names: `pr_url`, `repo` + `number`, or `repo` + `branch`
//! (the branch's single open pull request).

use harnx_github::{Github, GithubRequest, RepoContext};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};

/// GitHub's own limit for owner and repository names.
const MAX_NAME_BYTES: usize = 100;
/// Branch names are refs; GitHub caps ref names well below this.
const MAX_BRANCH_BYTES: usize = 255;
/// More open pull requests than this for one branch is reported as "several" anyway.
const BRANCH_PULLS_PER_PAGE: &str = "100";

/// One pull request: `owner/repo#number`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PrRef {
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

/// The tool arguments that name a pull request.
#[derive(Clone, Copy, Debug, Default)]
pub struct PrArgs<'a> {
    pub pr_url: Option<&'a str>,
    /// `owner/repo`.
    pub repo: Option<&'a str>,
    pub number: Option<u64>,
    pub branch: Option<&'a str>,
}

/// A pull request named directly, or a branch whose open pull request is looked up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrTarget {
    Pr(PrRef),
    Branch {
        owner: String,
        repo: String,
        branch: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PrRefError {
    #[error("name the pull request with pr_url, with repo and number, or with repo and branch")]
    MissingTarget,
    #[error("pass only one of pr_url, repo and number, or repo and branch")]
    AmbiguousTarget,
    #[error("pr_url must look like https://github.com/OWNER/REPO/pull/NUMBER")]
    InvalidUrl,
    #[error("repo must look like OWNER/REPO")]
    InvalidRepo,
    #[error("number must be a positive pull request number")]
    InvalidNumber,
    #[error("branch must be a non-empty branch name")]
    InvalidBranch,
    #[error("no open pull request for branch {branch} in {repo}")]
    NoOpenPr { repo: String, branch: String },
    #[error("branch {branch} in {repo} has several open pull requests ({prs}); pass pr_url or number instead")]
    SeveralOpenPrs {
        repo: String,
        branch: String,
        prs: String,
    },
    #[error("{0}")]
    Github(#[from] harnx_github::Error),
}

impl PrRef {
    pub fn new(owner: &str, repo: &str, number: u64) -> Result<Self, PrRefError> {
        if !valid_name(owner) || !valid_name(repo) {
            return Err(PrRefError::InvalidRepo);
        }
        if number == 0 {
            return Err(PrRefError::InvalidNumber);
        }
        Ok(Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            number,
        })
    }

    /// `https://<host>/OWNER/REPO/pull/NUMBER`, optionally followed by more path (such as
    /// `/files`). Any http(s) host is accepted so GitHub Enterprise URLs work.
    pub fn from_url(url: &str) -> Result<Self, PrRefError> {
        let (owner, repo, number) = pull_path(url).ok_or(PrRefError::InvalidUrl)?;
        let number = number.parse().map_err(|_| PrRefError::InvalidUrl)?;
        Self::new(&owner, &repo, number).map_err(|_| PrRefError::InvalidUrl)
    }

    /// `owner/repo#number`.
    pub fn label(&self) -> String {
        format!("{}/{}#{}", self.owner, self.repo, self.number)
    }

    pub fn repo_context(&self) -> RepoContext<'_> {
        RepoContext::ByName {
            owner: &self.owner,
            name: &self.repo,
        }
    }
}

impl PrTarget {
    pub fn from_args(args: PrArgs<'_>) -> Result<Self, PrRefError> {
        match (args.pr_url, args.repo, args.number, args.branch) {
            (Some(url), None, None, None) => PrRef::from_url(url).map(Self::Pr),
            (None, Some(repo), Some(number), None) => {
                let (owner, repo) = split_repo(repo)?;
                PrRef::new(owner, repo, number).map(Self::Pr)
            }
            (None, Some(repo), None, Some(branch)) => Self::branch(repo, branch),
            (None, None, None, None) => Err(PrRefError::MissingTarget),
            (None, Some(_), None, None) => Err(PrRefError::MissingTarget),
            _ => Err(PrRefError::AmbiguousTarget),
        }
    }

    fn branch(repo: &str, branch: &str) -> Result<Self, PrRefError> {
        let (owner, repo) = split_repo(repo)?;
        let branch = branch.trim();
        if branch.is_empty()
            || branch.len() > MAX_BRANCH_BYTES
            || branch.chars().any(char::is_control)
        {
            return Err(PrRefError::InvalidBranch);
        }
        Ok(Self::Branch {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            branch: branch.to_owned(),
        })
    }
}

/// Resolve `target` to one pull request. A branch must have exactly one open pull
/// request; that lookup is one GitHub request, retried once on a stale credential.
pub async fn resolve(github: &Github, target: &PrTarget) -> Result<PrRef, PrRefError> {
    match target {
        PrTarget::Pr(pr) => Ok(pr.clone()),
        PrTarget::Branch {
            owner,
            repo,
            branch,
        } => resolve_branch(github, owner, repo, branch).await,
    }
}

#[derive(Deserialize)]
struct OpenPull {
    number: u64,
    html_url: String,
}

async fn resolve_branch(
    github: &Github,
    owner: &str,
    repo: &str,
    branch: &str,
) -> Result<PrRef, PrRefError> {
    let mut url = github.api_url(&["repos", owner, repo, "pulls"]);
    url.query_pairs_mut()
        .append_pair("state", "open")
        .append_pair("head", &head_filter(owner, branch))
        .append_pair("per_page", BRANCH_PULLS_PER_PAGE);
    let context = RepoContext::ByName { owner, name: repo };
    let pulls: Vec<OpenPull> = github
        .with_credential(None, context, |credential| {
            let request = GithubRequest::new(Method::GET, url.clone());
            async move {
                let response = github.send_with(&credential, request).await?;
                decode_pulls(response.status, &response.body)
            }
        })
        .await?;
    single_pull(owner, repo, branch, pulls)
}

/// `owner:branch`, unless the caller already named a fork owner (`fork:branch`).
fn head_filter(owner: &str, branch: &str) -> String {
    if branch.contains(':') {
        branch.to_owned()
    } else {
        format!("{owner}:{branch}")
    }
}

fn decode_pulls(status: StatusCode, body: &[u8]) -> harnx_github::Result<Vec<OpenPull>> {
    match status {
        StatusCode::OK => serde_json::from_slice(body)
            .map_err(|_| harnx_github::Error::Upstream("malformed pull request list")),
        StatusCode::UNAUTHORIZED => Err(harnx_github::Error::Unauthorized),
        StatusCode::NOT_FOUND => Err(harnx_github::Error::NotFound),
        StatusCode::FORBIDDEN => Err(harnx_github::Error::Forbidden),
        _ => Err(harnx_github::Error::Upstream("pull request lookup failed")),
    }
}

fn single_pull(
    owner: &str,
    repo: &str,
    branch: &str,
    pulls: Vec<OpenPull>,
) -> Result<PrRef, PrRefError> {
    let full_repo = format!("{owner}/{repo}");
    match pulls.as_slice() {
        [] => Err(PrRefError::NoOpenPr {
            repo: full_repo,
            branch: branch.to_owned(),
        }),
        [pull] => Ok(PrRef {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            number: pull.number,
        }),
        several => Err(PrRefError::SeveralOpenPrs {
            repo: full_repo,
            branch: branch.to_owned(),
            prs: several
                .iter()
                .map(|pull| format!("#{} {}", pull.number, pull.html_url))
                .collect::<Vec<_>>()
                .join(", "),
        }),
    }
}

fn split_repo(repo: &str) -> Result<(&str, &str), PrRefError> {
    let (owner, name) = repo.trim().split_once('/').ok_or(PrRefError::InvalidRepo)?;
    if !valid_name(owner) || !valid_name(name) {
        return Err(PrRefError::InvalidRepo);
    }
    Ok((owner, name))
}

/// An owner or repository name GitHub could have.
pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Owner, repository and number text of an http(s) pull request URL.
fn pull_path(url: &str) -> Option<(String, String, String)> {
    let url = url::Url::parse(url.trim())
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))?;
    let segments: Vec<&str> = url.path_segments()?.collect();
    let [owner, repo, "pull", number, ..] = segments.as_slice() else {
        return None;
    };
    Some((owner.to_string(), repo.to_string(), number.to_string()))
}

#[cfg(test)]
mod tests;
