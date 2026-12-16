// SPDX-License-Identifier: MIT OR Apache-2.0

//! `watch_pull_request`: resolve the pull request, read it once for a baseline and store
//! (or renew) the watch with the caller's delivery route.

use super::{
    fail, specs::WatchArgs, Caller, GithubAccess, ToolDeps, ToolResult, SESSION_CLUSTER_ENV,
};
use crate::{
    pr_ref::{self, PrArgs, PrRef, PrRefError, PrTarget},
    watch::{
        baseline,
        clock::{later, seconds_delay},
        ignoring_low_remaining_pauses, render, Batch, Event, FetchOutcome, Snapshot, Tick,
        WatchingSession,
    },
};
use chrono::{DateTime, Utc};
use harnx_blob_store::pr_watches::{Registered, Registration, RegistrationKind, WriteError};
use harnx_github::Error as GithubError;
use harnx_session_delivery::{capture_route, session_metadata, DeliveryRoute, RouteError};
use harnx_toolset::ToolInvokeError;
use serde_json::json;

fn route_error(error: RouteError) -> ToolInvokeError {
    fail(match error {
        RouteError::NotLeased => {
            "session_not_leased: no worker holds this session, so updates could not reach it".to_owned()
        }
        RouteError::ClusterUnset => format!(
            "session_cluster_unset: this session runs on a cluster worker; start the github_pr server with --session-cluster or {SESSION_CLUSTER_ENV} so watch updates can reach it"
        ),
        RouteError::Unavailable(error) => format!("unavailable: reading the session lease: {error:#}"),
    })
}

pub(super) fn pr_error(error: PrRefError) -> ToolInvokeError {
    let code = match error {
        PrRefError::NoOpenPr { .. } => "no_open_pr",
        PrRefError::SeveralOpenPrs { .. } => "several_open_prs",
        _ => "invalid_request",
    };
    fail(format!("{code}: {error}"))
}

/// A failed branch lookup, with the same codes (and resume time) as a failed read.
fn resolve_error(github: &GithubAccess, error: PrRefError, now: DateTime<Utc>) -> ToolInvokeError {
    let PrRefError::Github(error) = error else {
        return pr_error(error);
    };
    match error {
        GithubError::Paused { resume_at, .. } => rate_limited(resume_at),
        // The pause the policy set from this response, which also counts repeated hits.
        GithubError::RateLimited(throttle) => rate_limited(
            github
                .policy
                .latest_hard_pause()
                .unwrap_or_else(|| later(now, seconds_delay(throttle.retry_after_seconds))),
        ),
        GithubError::Unauthorized | GithubError::Forbidden | GithubError::NotFound => fail(
            format!("pr_not_accessible: the configured GitHub credentials can't read this repository: {error}"),
        ),
        other => fail(format!("github_unavailable: {other}")),
    }
}

fn rate_limited(resume_at: DateTime<Utc>) -> ToolInvokeError {
    fail(format!(
        "rate_limited: GitHub requests are paused until {resume_at}; try again after that"
    ))
}

pub(super) fn no_credentials() -> ToolInvokeError {
    fail("github_credentials_missing: no GitHub credentials are configured; set GITHUB_APP_ID and GITHUB_APP_PRIVATE_KEY, GH_TOKEN or GITHUB_TOKEN for the github_pr server")
}

/// Registration's fetch outcome as a snapshot, or the error the caller sees.
fn snapshot_or_error(outcome: FetchOutcome) -> Result<Snapshot, ToolInvokeError> {
    match outcome {
        FetchOutcome::Complete(snapshot) => Ok(*snapshot),
        FetchOutcome::RateLimited { resume_at, .. } | FetchOutcome::Paused { resume_at, .. } => {
            Err(rate_limited(resume_at))
        }
        FetchOutcome::Transient(error) => Err(fail(format!("github_unavailable: {error}"))),
        FetchOutcome::NotAccessible(error) => Err(fail(format!(
            "pr_not_accessible: the configured GitHub credentials can't read this pull request: {error}"
        ))),
    }
}

/// The owner and name GitHub reports, so differently cased input maps to one watch.
fn canonical(snapshot: &Snapshot, pr: &PrRef) -> (String, String) {
    snapshot.pull.base.as_ref().map_or_else(
        || (pr.owner.clone(), pr.repo.clone()),
        |base| (base.repo.owner.login.clone(), base.repo.name.clone()),
    )
}

impl ToolDeps {
    pub(super) async fn watch(&self, caller: Caller, args: WatchArgs) -> ToolResult {
        let github = self.github.as_ref().ok_or_else(no_credentials)?;
        let target = PrTarget::from_args(PrArgs {
            pr_url: args.pr_url.as_deref(),
            repo: args.repo.as_deref(),
            number: args.number,
            branch: args.branch.as_deref(),
        })
        .map_err(pr_error)?;
        let (route, session_created_at) = self.reach(&caller).await?;
        let (pr, snapshot) =
            ignoring_low_remaining_pauses(read(github, &target, self.clock.now())).await?;
        let author = github.fetcher.self_author();
        let session = WatchingSession {
            session_id: &caller.session_id,
            storage_key: &caller.storage_key,
            author: author.as_ref(),
        };
        let fresh = baseline(&snapshot, session)
            .map_err(|closed| fail(format!("pr_closed: {closed}; there is nothing to watch")))?;
        let (owner, repo) = canonical(&snapshot, &pr);
        let now = self.clock.now();
        let registration = Registration {
            storage_key: caller.storage_key,
            session_id: caller.session_id,
            agent: caller.agent,
            session_created_at,
            owner,
            repo,
            number: pr.number,
            pr_url: snapshot.pull.html_url,
            route,
            now,
            expires_at: now + self.settings.ttl,
            cursors: serde_json::to_value(&fresh.cursors).map_err(|e| fail(e.to_string()))?,
            next_poll_at: now + self.settings.active,
        };
        let registered = self.store(&registration).await?;
        Ok(reply(&registered, &fresh.current))
    }

    /// The caller's delivery route (as stored) and its session's creation time.
    async fn reach(
        &self,
        caller: &Caller,
    ) -> Result<(serde_json::Value, chrono::DateTime<chrono::Utc>), ToolInvokeError> {
        let route = capture_route(
            &self.jetstream,
            &caller.storage_key,
            self.session_cluster.as_deref(),
        )
        .await
        .map_err(route_error)?;
        let metadata = session_metadata(&self.jetstream, &caller.storage_key)
            .await
            .map_err(|error| {
                fail(format!(
                    "unavailable: reading the session record: {error:#}"
                ))
            })?
            .ok_or_else(|| fail("session_not_found: the calling session has no session record"))?;
        Ok((route_value(&route)?, metadata.created_at))
    }

    async fn store(&self, registration: &Registration) -> Result<Registered, ToolInvokeError> {
        self.watches
            .upsert_registration(registration)
            .await
            .map_err(|error| match error {
                WriteError::Conflict => {
                    fail("conflict: the watch changed while registering; try again")
                }
                WriteError::Unavailable(error) => {
                    fail(format!("unavailable: storing the watch: {error:#}"))
                }
            })
    }
}

/// The tool result for a stored registration whose pull request currently shows `current`.
fn reply(registered: &Registered, current: &[Event]) -> serde_json::Value {
    let watch = &registered.stored.watch;
    let label = format!("{}/{}#{}", watch.owner, watch.repo, watch.number);
    let summary = (!current.is_empty()).then(|| {
        render(Batch {
            label: &label,
            pr_url: &watch.pr_url,
            events: current,
            incomplete: false,
        })
    });
    let status = match registered.kind {
        RegistrationKind::Renewed => "renewed",
        RegistrationKind::Created | RegistrationKind::Replaced => "watching",
    };
    json!({
        "status": status,
        "pull_request": label,
        "pr_url": watch.pr_url,
        "expires_at": watch.expires_at,
        "next_poll_at": watch.next_poll_at,
        "current_summary": summary,
    })
}

fn route_value(route: &DeliveryRoute) -> Result<serde_json::Value, ToolInvokeError> {
    serde_json::to_value(route).map_err(|error| fail(error.to_string()))
}

/// The pull request `target` names; a branch is looked up on GitHub.
pub(super) async fn resolve(
    github: &GithubAccess,
    target: &PrTarget,
    now: DateTime<Utc>,
) -> Result<PrRef, ToolInvokeError> {
    pr_ref::resolve(&github.github, target)
        .await
        .map_err(|error| resolve_error(github, error, now))
}

/// Resolve `target` and read the pull request once.
async fn read(
    github: &GithubAccess,
    target: &PrTarget,
    now: DateTime<Utc>,
) -> Result<(PrRef, Snapshot), ToolInvokeError> {
    let pr = resolve(github, target, now).await?;
    let snapshot = snapshot_or_error(github.fetcher.fetch(&Tick::default(), &pr).await)?;
    Ok((pr, snapshot))
}
