// SPDX-License-Identifier: MIT OR Apache-2.0

//! `watch_pull_request`: resolve the pull request, read it once for a baseline and store
//! (or renew) the watch with the caller's delivery route. A branch with no open pull
//! request yet is stored as a waiting watch, which the poller binds once one opens.

use super::{
    fail,
    specs::{Targeted, WatchArgs},
    watch_target::{BranchRef, WatchTarget},
    Caller, GithubAccess, ToolDeps, ToolResult, SESSION_CLUSTER_ENV,
};
use crate::{
    pr_ref::PrRef,
    watch::{
        baseline, diff::Baseline, diff::PrClosed, ignoring_low_remaining_pauses, Cursors, Snapshot,
        Tick, WatchingSession,
    },
};
use chrono::{DateTime, Utc};
use harnx_blob_store::pr_watches::{BranchTarget, PrWatch, Registration, StoredPrWatch};
use harnx_session_delivery::{capture_route, session_metadata, DeliveryRoute, RouteError};
use harnx_toolset::ToolInvokeError;
use serde_json::Value;

mod github;
mod records;
mod reply;

use github::{canonical, closed, fetched, read};
pub(super) use github::{no_credentials, open_pull, pr_error, resolve};
use reply::reply;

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

/// Who registers, and when.
struct Registrant {
    caller: Caller,
    route: Value,
    session_created_at: DateTime<Utc>,
    now: DateTime<Utc>,
}

impl Registrant {
    /// `snapshot`'s baseline as this session sees it (its own comments don't count).
    fn baseline(&self, github: &GithubAccess, snapshot: &Snapshot) -> Result<Baseline, PrClosed> {
        let author = github.fetcher.self_author();
        let session = WatchingSession {
            session_id: &self.caller.session_id,
            storage_key: &self.caller.storage_key,
            author: author.as_ref(),
        };
        baseline(snapshot, session)
    }

    /// Whether `watch` is a live watch of this session incarnation.
    fn owns(&self, watch: &PrWatch) -> bool {
        watch.session_created_at == self.session_created_at && watch.expires_at > self.now
    }
}

/// Which watch a registration writes: its repository, its branch target if it was
/// registered by branch, and its pull request (number and URL) once known.
#[derive(Clone)]
struct Identity {
    owner: String,
    repo: String,
    branch: Option<BranchTarget>,
    pull: Option<(u64, String)>,
}

impl Identity {
    fn of(watch: PrWatch) -> Self {
        Self {
            owner: watch.owner,
            repo: watch.repo,
            branch: watch.branch,
            pull: watch.number.zip(watch.pr_url),
        }
    }
}

impl ToolDeps {
    pub(super) async fn watch(&self, caller: Caller, args: WatchArgs) -> ToolResult {
        let github = self.github.as_ref().ok_or_else(no_credentials)?;
        let target = WatchTarget::from_args(
            args.target(),
            args.head_owner.as_deref(),
            args.base.as_deref(),
        )?;
        let (route, session_created_at) = self.reach(&caller).await?;
        let who = Registrant {
            caller,
            route,
            session_created_at,
            now: self.clock.now(),
        };
        ignoring_low_remaining_pauses(async {
            match target {
                WatchTarget::Pr(pr) => self.watch_pr(github, &who, &pr).await,
                WatchTarget::Branch(branch) => self.watch_branch(github, &who, &branch).await,
            }
        })
        .await
    }

    async fn watch_pr(&self, github: &GithubAccess, who: &Registrant, pr: &PrRef) -> ToolResult {
        let snapshot = read(github, pr).await?;
        let fresh = who.baseline(github, &snapshot).map_err(closed)?;
        let (owner, repo) = canonical(&snapshot, pr);
        let identity = Identity {
            owner,
            repo,
            branch: None,
            pull: Some((pr.number, snapshot.pull.html_url)),
        };
        self.register_bound(who, identity, &fresh).await
    }

    /// A branch registration. An existing watch of this branch is renewed as it is
    /// (waiting or bound); otherwise the branch's open pull requests decide: none
    /// stores a waiting watch, one binds now, several is an error.
    async fn watch_branch(
        &self,
        github: &GithubAccess,
        who: &Registrant,
        branch: &BranchRef,
    ) -> ToolResult {
        let tick = Tick::default();
        let repository = github
            .fetcher
            .repository(&tick, &branch.owner, &branch.repo)
            .await;
        let repository = fetched(
            repository,
            &format!(
                "repository {}/{}, or it doesn't exist",
                branch.owner, branch.repo
            ),
        )?;
        let target = branch.target(&repository.owner);
        let waiting = Identity {
            owner: repository.owner,
            repo: repository.name,
            branch: Some(target.clone()),
            pull: None,
        };
        let registration = self.registration(who, waiting.clone(), &Cursors::default())?;
        if let Some(existing) = self.own_record(who, &registration).await? {
            return self.renew(github, who, &registration, &existing).await;
        }
        let (owner, repo) = (&waiting.owner, &waiting.repo);
        let pulls = github.fetcher.open_pulls(&tick, owner, repo, &target).await;
        let pulls = fetched(pulls, &format!("the pull requests of {owner}/{repo}"))?;
        if pulls.is_empty() {
            return self.register_waiting(&registration).await;
        }
        let pr = branch.single(owner, repo, &pulls)?;
        let snapshot = read(github, &pr).await?;
        match who.baseline(github, &snapshot) {
            Ok(fresh) => {
                let bound = Identity {
                    pull: Some((pr.number, snapshot.pull.html_url)),
                    ..waiting
                };
                self.register_bound(who, bound, &fresh).await
            }
            // Closed since it was listed: wait for the next one instead.
            Err(_) => self.register_waiting(&registration).await,
        }
    }

    async fn register_waiting(&self, registration: &Registration) -> ToolResult {
        let registered = self.store(registration).await?;
        Ok(reply(&registered, &[]))
    }

    /// Store a watch of a pull request whose baseline is `fresh`. When this session
    /// already watches that pull request under another key (by number and by
    /// branch), that watch is renewed instead, so one stream reports it. Best
    /// effort: concurrent registrations aren't serialized against each other.
    async fn register_bound(
        &self,
        who: &Registrant,
        identity: Identity,
        fresh: &Baseline,
    ) -> ToolResult {
        let mut registration = self.registration(who, identity, &fresh.cursors)?;
        if let Some(other) = self.other_watch_of_pull(who, &registration).await? {
            registration = self.registration(who, Identity::of(other.watch), &fresh.cursors)?;
        }
        let registered = self.store(&registration).await?;
        Ok(reply(&registered, &fresh.current))
    }

    /// Renew `existing`, this session's live watch under `registration`'s key,
    /// reporting what its pull request shows now when it's bound to one. A bound
    /// watch is re-registered under its own identity, so a record removed in the
    /// meantime comes back bound (with a fresh baseline) rather than waiting.
    async fn renew(
        &self,
        github: &GithubAccess,
        who: &Registrant,
        registration: &Registration,
        existing: &StoredPrWatch,
    ) -> ToolResult {
        let watch = &existing.watch;
        let Some(number) = watch.number else {
            return self.register_waiting(registration).await;
        };
        let pr = PrRef {
            owner: watch.owner.clone(),
            repo: watch.repo.clone(),
            number,
        };
        let snapshot = read(github, &pr).await?;
        let fresh = who.baseline(github, &snapshot).map_err(closed)?;
        let bound = self.registration(who, Identity::of(watch.clone()), &fresh.cursors)?;
        let registered = self.store(&bound).await?;
        Ok(reply(&registered, &fresh.current))
    }

    /// The registration `who` makes for `identity`, with `cursors` as a new
    /// record's baseline.
    fn registration(
        &self,
        who: &Registrant,
        identity: Identity,
        cursors: &Cursors,
    ) -> Result<Registration, ToolInvokeError> {
        let (number, pr_url) = identity.pull.unzip();
        Ok(Registration {
            storage_key: who.caller.storage_key.clone(),
            session_id: who.caller.session_id.clone(),
            agent: who.caller.agent.clone(),
            session_created_at: who.session_created_at,
            owner: identity.owner,
            repo: identity.repo,
            branch: identity.branch,
            number,
            pr_url,
            route: who.route.clone(),
            now: who.now,
            expires_at: who.now + self.settings.ttl,
            cursors: serde_json::to_value(cursors).map_err(|e| fail(e.to_string()))?,
            next_poll_at: who.now + self.settings.active,
        })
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
}

fn route_value(route: &DeliveryRoute) -> Result<serde_json::Value, ToolInvokeError> {
    serde_json::to_value(route).map_err(|error| fail(error.to_string()))
}
