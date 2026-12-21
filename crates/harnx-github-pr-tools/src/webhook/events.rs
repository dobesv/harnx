// SPDX-License-Identifier: MIT OR Apache-2.0

//! The parts of GitHub webhook payloads that identify a pull request. Unknown fields
//! are ignored; nothing else in a payload is read.

use super::Target;
use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde::Deserialize;

#[derive(Deserialize)]
struct Account {
    login: String,
}

#[derive(Deserialize)]
struct Repository {
    name: String,
    owner: Account,
}

#[derive(Deserialize)]
struct Numbered {
    number: u64,
}

#[derive(Deserialize)]
struct HeadRepository {
    owner: Account,
}

#[derive(Deserialize)]
struct Head {
    #[serde(rename = "ref")]
    branch: String,
    #[serde(default)]
    repo: Option<HeadRepository>,
    #[serde(default)]
    user: Option<Account>,
}

#[derive(Deserialize)]
struct Base {
    #[serde(rename = "ref")]
    branch: String,
}

#[derive(Deserialize)]
struct PullRequestBranches {
    head: Head,
    base: Base,
}

/// `pull_request`.
#[derive(Deserialize)]
struct PullRequestEvent {
    number: u64,
    repository: Repository,
    pull_request: PullRequestBranches,
}

/// `pull_request_review`, `pull_request_review_comment`, `pull_request_review_thread`.
#[derive(Deserialize)]
struct ReviewEvent {
    repository: Repository,
    pull_request: Numbered,
}

#[derive(Deserialize)]
struct Issue {
    number: u64,
    /// Present (non-null) only when the issue is a pull request.
    #[serde(default)]
    pull_request: Option<serde_json::Value>,
}

/// `issue_comment`.
#[derive(Deserialize)]
struct IssueCommentEvent {
    repository: Repository,
    issue: Issue,
}

#[derive(Deserialize)]
struct Check {
    #[serde(default)]
    pull_requests: Vec<Numbered>,
}

/// `check_run`.
#[derive(Deserialize)]
struct CheckRunEvent {
    repository: Repository,
    check_run: Check,
}

/// `check_suite`.
#[derive(Deserialize)]
struct CheckSuiteEvent {
    repository: Repository,
    check_suite: Check,
}

/// The pull requests a delivery of `event` (the `X-GitHub-Event` header) with `body`
/// concerns. Events that can't name a pull request (`ping`, `push`, `status`, an
/// `issue_comment` on a plain issue, ...) give none. A handled event whose body lacks
/// the fields it needs is an error.
pub fn targets(event: &str, body: &[u8]) -> Result<Vec<Target>> {
    match event {
        "pull_request" => parse(event, body).map(pull_request),
        "pull_request_review" | "pull_request_review_comment" | "pull_request_review_thread" => {
            parse(event, body).map(review)
        }
        "issue_comment" => parse(event, body).map(issue_comment),
        "check_run" => parse(event, body).map(|e: CheckRunEvent| checks(e.repository, e.check_run)),
        "check_suite" => {
            parse(event, body).map(|e: CheckSuiteEvent| checks(e.repository, e.check_suite))
        }
        _ => Ok(Vec::new()),
    }
}

fn parse<T: DeserializeOwned>(event: &str, body: &[u8]) -> Result<T> {
    serde_json::from_slice(body).with_context(|| format!("parse {event} webhook payload"))
}

fn by_number(repository: &Repository, number: u64) -> Target {
    Target::PrNumber {
        owner: repository.owner.login.clone(),
        repo: repository.name.clone(),
        number,
    }
}

fn pull_request(event: PullRequestEvent) -> Vec<Target> {
    let PullRequestEvent {
        number,
        repository,
        pull_request,
    } = event;
    let mut targets = vec![by_number(&repository, number)];
    let head = pull_request.head;
    let head_owner = head.repo.map(|repo| repo.owner).or(head.user);
    targets.extend(head_owner.map(|head_owner| Target::PrHead {
        owner: repository.owner.login,
        repo: repository.name,
        head_owner: head_owner.login,
        branch: head.branch,
        base: pull_request.base.branch,
    }));
    targets
}

fn review(event: ReviewEvent) -> Vec<Target> {
    vec![by_number(&event.repository, event.pull_request.number)]
}

fn issue_comment(event: IssueCommentEvent) -> Vec<Target> {
    let issue = event.issue;
    issue
        .pull_request
        .map(|_| by_number(&event.repository, issue.number))
        .into_iter()
        .collect()
}

fn checks(repository: Repository, check: Check) -> Vec<Target> {
    check
        .pull_requests
        .iter()
        .map(|pull| by_number(&repository, pull.number))
        .collect()
}

#[cfg(test)]
mod tests;
