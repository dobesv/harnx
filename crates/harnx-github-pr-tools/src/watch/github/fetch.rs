// SPDX-License-Identifier: MIT OR Apache-2.0

//! Read one pull request's snapshot: `pulls/{n}`, then its check runs, statuses,
//! comments, review comments and reviews.

use super::{
    cache::Tick,
    lists::{array, check_runs, ListKind, ListRead, PageSizes},
    model::{AuthenticatedUser, PullRequest, Snapshot},
    read::{ReadError, Reader},
};
use crate::{
    pr_ref::PrRef,
    watch::{
        diff::{has_marker, SelfAuthor},
        ratelimit::RateLimitPolicy,
    },
};
use chrono::{DateTime, Utc};
use harnx_github::{Bucket, Credential, Github};
use std::sync::{Arc, OnceLock};

/// How a snapshot fetch ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchOutcome {
    /// Every read succeeded, or the pull request is closed and some lists can't ever be
    /// read (404, another 4xx, over the size cap, undecodable, too many pages): those
    /// are `None` (see `Snapshot::is_complete`) and the batch gets the incomplete notice.
    Complete(Box<Snapshot>),
    /// Network trouble, a 5xx or 3xx, a malformed body or a failed later page (for a
    /// closed pull request, only failures that might pass on a retry).
    Transient(String),
    /// GitHub rate-limited `bucket`; the policy pauses it until `resume_at`.
    RateLimited {
        bucket: Bucket,
        resume_at: DateTime<Utc>,
    },
    /// The credential can't see the pull request (401 after retry, 403, 404).
    NotAccessible(String),
    /// The policy had paused `bucket`; nothing more was sent.
    Paused {
        bucket: Bucket,
        resume_at: DateTime<Utc>,
    },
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

    fn failed(&self, error: ReadError) -> FetchOutcome {
        match error {
            ReadError::Paused { bucket, resume_at } => FetchOutcome::Paused { bucket, resume_at },
            ReadError::RateLimited(bucket) => FetchOutcome::RateLimited {
                bucket,
                resume_at: self.policy.resume_at(bucket),
            },
            error @ (ReadError::Unauthorized | ReadError::Forbidden | ReadError::NotFound) => {
                FetchOutcome::NotAccessible(error.to_string())
            }
            error => FetchOutcome::Transient(error.to_string()),
        }
    }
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
