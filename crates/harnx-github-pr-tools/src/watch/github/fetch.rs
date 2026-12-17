// SPDX-License-Identifier: MIT OR Apache-2.0

//! Read one pull request's snapshot: `pulls/{n}`, then its check runs, statuses,
//! comments, review comments and reviews. Also find the open pull requests from a
//! branch, for watches still waiting for one.

use super::{
    cache::Tick,
    lists::{array, check_runs, ListKind, ListRead, PageSizes},
    model::{AuthenticatedUser, PullRequest, Snapshot},
    read::{ReadError, Reader},
};
use crate::{
    pr_ref::{valid_name, PrRef},
    watch::{
        diff::{has_marker, SelfAuthor},
        ratelimit::RateLimitPolicy,
    },
};
use chrono::{DateTime, Utc};
use harnx_blob_store::pr_watches::BranchTarget;
use harnx_github::{Bucket, Credential, Github, RepoContext};
use serde::{de::DeserializeOwned, Deserialize};
use std::sync::{Arc, OnceLock};
use url::Url;

/// Pull requests one branch lookup reads. A lookup only needs to tell none, one and
/// several apart, so the first page is enough.
const OPEN_PULLS_PER_PAGE: &str = "100";

/// How a snapshot fetch ended.
pub type FetchOutcome = Fetched<Box<Snapshot>>;

/// How a branch lookup ended: the open pull requests from the branch, or why there's
/// no answer.
pub type LookupOutcome = Fetched<Vec<OpenPull>>;

/// How a read of `T` ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fetched<T> {
    /// Every read succeeded. For a snapshot of a closed pull request, some lists may
    /// be missing because they can't ever be read (404, another 4xx, over the size cap,
    /// undecodable, too many pages): those are `None` (see `Snapshot::is_complete`) and
    /// the batch gets the incomplete notice.
    Complete(T),
    /// Network trouble, a 5xx or 3xx, a malformed body or a failed later page (for a
    /// closed pull request, only failures that might pass on a retry).
    Transient(String),
    /// GitHub rate-limited `bucket`; the policy pauses it until `resume_at`.
    RateLimited {
        bucket: Bucket,
        resume_at: DateTime<Utc>,
    },
    /// The credential can't see the pull request or repository (401 after retry, 403,
    /// 404).
    NotAccessible(String),
    /// The policy had paused `bucket`; nothing more was sent.
    Paused {
        bucket: Bucket,
        resume_at: DateTime<Utc>,
    },
}

impl<T> Fetched<T> {
    /// `f` of a complete read; any other outcome as is. Not named `and_then`:
    /// rustqual resolves method calls by name, and an `and_then` here would pull
    /// every `Option::and_then` caller in the workspace into its call graph.
    fn then_complete<U>(self, f: impl FnOnce(T) -> Fetched<U>) -> Fetched<U> {
        match self {
            Self::Complete(value) => f(value),
            Self::Transient(error) => Fetched::Transient(error),
            Self::RateLimited { bucket, resume_at } => Fetched::RateLimited { bucket, resume_at },
            Self::NotAccessible(error) => Fetched::NotAccessible(error),
            Self::Paused { bucket, resume_at } => Fetched::Paused { bucket, resume_at },
        }
    }
}

/// Fetches snapshots through a client built with `watch_client_options`, keeping the
/// ETag cache and page sizes across wakes.
pub struct Fetcher {
    reader: Reader,
    sizes: PageSizes,
    policy: Arc<RateLimitPolicy>,
    /// The identity comments are posted with: fixed for an App, else the token's login,
    /// looked up the first time a snapshot carries an attribution marker.
    author: OnceLock<SelfAuthor>,
}

impl Fetcher {
    /// `policy` must be the one installed in `github`'s client options.
    pub fn new(github: Arc<Github>, policy: Arc<RateLimitPolicy>) -> Self {
        Self {
            reader: Reader::new(github),
            sizes: PageSizes::default(),
            policy,
            author: OnceLock::new(),
        }
    }

    /// Credentials are a GitHub App's: its comments carry `performed_via_github_app`.
    #[must_use]
    pub fn with_app(self, app_id: Option<u64>) -> Self {
        if let Some(id) = app_id {
            let _ = self.author.set(SelfAuthor::App(id));
        }
        self
    }

    /// The identity the credentials post as, once known. Until then no comment counts
    /// as the watcher's own.
    pub fn self_author(&self) -> Option<SelfAuthor> {
        self.author.get().cloned()
    }

    /// Fetch `pr`'s snapshot. Requests already made in `tick` are reused.
    pub async fn fetch(&self, tick: &Tick, pr: &PrRef) -> FetchOutcome {
        // Dropping this future (a cancelled tool call) drops the guard, which ends the
        // fetch as incomplete so later pauses aren't deferred forever.
        let run = self.policy.begin_fetch();
        let result = self
            .reader
            .github
            .with_credential(None, pr.repo_context(), |credential| {
                self.snapshot(tick, pr, credential)
            })
            .await;
        run.finish(result.as_ref().is_ok_and(Snapshot::is_complete));
        result.map_or_else(
            |error| self.failed(error),
            |snapshot| FetchOutcome::Complete(Box::new(snapshot)),
        )
    }

    async fn snapshot(
        &self,
        tick: &Tick,
        pr: &PrRef,
        credential: Credential,
    ) -> Result<Snapshot, ReadError> {
        let number = pr.number.to_string();
        let url = self
            .reader
            .github
            .api_url(&["repos", &pr.owner, &pr.repo, "pulls", &number]);
        let body = self.reader.read(tick, &credential, url).await?;
        let pull: PullRequest = serde_json::from_slice(&body)
            .map_err(|e| ReadError::Transient(format!("malformed pull request: {e}")))?;
        self.confirm(&credential, &pull, pr);
        let lists = ListRead {
            reader: &self.reader,
            sizes: &self.sizes,
            tick,
            credential: &credential,
            pr,
            sha: &pull.head.sha,
        };
        let closed = pull.is_closed();
        let check_runs = settle(lists.all(ListKind::CheckRuns, check_runs).await, closed)?;
        let statuses = settle(lists.all(ListKind::Statuses, array).await, closed)?;
        let issue_comments = settle(lists.all(ListKind::IssueComments, array).await, closed)?;
        let review_comments = settle(lists.all(ListKind::ReviewComments, array).await, closed)?;
        let reviews = settle(lists.all(ListKind::Reviews, array).await, closed)?;
        let snapshot = Snapshot {
            pull,
            check_runs,
            statuses,
            issue_comments,
            review_comments,
            reviews,
        };
        if self.author.get().is_none() && carries_marker(&snapshot) {
            self.learn_login(tick, &credential).await;
        }
        Ok(snapshot)
    }

    /// Look up the token's login. A failure leaves the identity unknown, so comments
    /// keep being reported, and the next snapshot with a marker tries again.
    async fn learn_login(&self, tick: &Tick, credential: &Credential) {
        let url = self.reader.github.api_url(&["user"]);
        let user = match self.reader.read(tick, credential, url).await {
            Ok(body) => {
                serde_json::from_slice::<AuthenticatedUser>(&body).map_err(|e| e.to_string())
            }
            Err(error) => Err(error.to_string()),
        };
        match user {
            Ok(user) => {
                let _ = self.author.set(SelfAuthor::Login(user.login));
            }
            Err(error) => log::warn!("github_pr: can't read the token's login: {error}"),
        }
    }

    /// Bind the repository to a looked-up App installation once its token has read the
    /// pull request, so later polls skip the installation lookup.
    fn confirm(&self, credential: &Credential, pull: &PullRequest, pr: &PrRef) {
        let Some(repo) = pull.base.as_ref().map(|base| &base.repo) else {
            return;
        };
        if repo.owner.login.eq_ignore_ascii_case(&pr.owner)
            && repo.name.eq_ignore_ascii_case(&pr.repo)
        {
            self.reader.github.confirm_installation(
                credential,
                repo.id,
                &repo.owner.login,
                &repo.name,
            );
        }
    }

    /// The open pull requests from `target`'s head into `owner/repo` (into
    /// `target.base` only, when set), newest first as GitHub lists them. One
    /// conditional request, shared with other lookups of this `tick`.
    pub async fn open_pulls(
        &self,
        tick: &Tick,
        owner: &str,
        repo: &str,
        target: &BranchTarget,
    ) -> LookupOutcome {
        let mut url = self.reader.github.api_url(&["repos", owner, repo, "pulls"]);
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("state", "open")
                .append_pair("head", &head_filter(target));
            if let Some(base) = &target.base {
                query.append_pair("base", base);
            }
            query.append_pair("per_page", OPEN_PULLS_PER_PAGE);
        }
        self.read_json(tick, owner, repo, url, "pull request list")
            .await
    }

    /// `owner/repo` under the owner and name GitHub reports for it, which also
    /// tells a misspelled or unreadable repository apart up front.
    pub async fn repository(&self, tick: &Tick, owner: &str, repo: &str) -> Fetched<RepoName> {
        let url = self.reader.github.api_url(&["repos", owner, repo]);
        self.read_json::<RepositoryBody>(tick, owner, repo, url, "repository")
            .await
            .then_complete(|body| match RepoName::parse(&body.full_name) {
                Some(name) => Fetched::Complete(name),
                None => Fetched::Transient(format!(
                    "malformed repository: full_name {:?} isn't owner/name",
                    body.full_name
                )),
            })
    }

    /// One conditional read of `url` in `owner/repo`, decoded as `T`.
    ///
    /// Leaves GitHub App installation bindings unconfirmed: waiting branch polls
    /// usually return an empty list with no repository id, and fetching
    /// `GET /repos/{owner}/{repo}` just to bind would cost an extra request to save
    /// one installation lookup. Once a watch binds, [`Self::fetch`] confirms it.
    async fn read_json<T: DeserializeOwned>(
        &self,
        tick: &Tick,
        owner: &str,
        repo: &str,
        url: Url,
        what: &str,
    ) -> Fetched<T> {
        let run = self.policy.begin_fetch();
        let context = RepoContext::ByName { owner, name: repo };
        let result = self
            .reader
            .github
            .with_credential(None, context, |credential| {
                let url = url.clone();
                async move {
                    let body = self.reader.read(tick, &credential, url).await?;
                    serde_json::from_slice(&body)
                        .map_err(|e| ReadError::Transient(format!("malformed {what}: {e}")))
                }
            })
            .await;
        run.finish(result.is_ok());
        result.map_or_else(|error| self.failed(error), Fetched::Complete)
    }

    fn failed<T>(&self, error: ReadError) -> Fetched<T> {
        match error {
            ReadError::Paused { bucket, resume_at } => Fetched::Paused { bucket, resume_at },
            ReadError::RateLimited(bucket) => Fetched::RateLimited {
                bucket,
                resume_at: self.policy.resume_at(bucket),
            },
            error @ (ReadError::Unauthorized | ReadError::Forbidden | ReadError::NotFound) => {
                Fetched::NotAccessible(error.to_string())
            }
            error => Fetched::Transient(error.to_string()),
        }
    }
}

/// One open pull request a branch lookup found.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct OpenPull {
    pub number: u64,
    pub html_url: String,
}

/// A repository's owner and name as GitHub reports them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoName {
    pub owner: String,
    pub name: String,
}

impl RepoName {
    /// The owner and name in a repository's `full_name`, when both are names
    /// GitHub could have.
    pub(crate) fn parse(full_name: &str) -> Option<Self> {
        let (owner, name) = full_name.split_once('/')?;
        (valid_name(owner) && valid_name(name)).then(|| Self {
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    }
}

/// The part of GitHub's repository response the lookup reads.
#[derive(Deserialize)]
struct RepositoryBody {
    full_name: String,
}

/// GitHub's `head` filter for `target`: `head_owner:branch`.
pub fn head_filter(target: &BranchTarget) -> String {
    format!("{}:{}", target.head_owner, target.branch)
}

fn carries_marker(snapshot: &Snapshot) -> bool {
    let bodies = snapshot
        .issue_comments
        .iter()
        .flatten()
        .map(|c| c.body.as_deref())
        .chain(
            snapshot
                .review_comments
                .iter()
                .flatten()
                .map(|c| c.body.as_deref()),
        )
        .chain(snapshot.reviews.iter().flatten().map(|r| r.body.as_deref()));
    bodies.flatten().any(has_marker)
}

/// An open pull request needs every list. A closed one may go without a list that
/// can't ever be read (404, too large, another 4xx, a body that doesn't decode, too many
/// pages); anything that might succeed later (auth refresh, rate limits, pauses, network
/// trouble, 5xx) fails the fetch so the watch retries instead of ending on partial data.
fn settle<T>(result: Result<T, ReadError>, closed: bool) -> Result<Option<T>, ReadError> {
    match result {
        Ok(items) => Ok(Some(items)),
        Err(ReadError::NotFound | ReadError::TooLarge(_) | ReadError::Permanent(_)) if closed => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests;
