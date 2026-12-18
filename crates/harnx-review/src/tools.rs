// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `reviews` toolset, hosted in-process over the harnx tool protocol.
//!
//! `link` opens the review for a pushed head and `link_plan` (local mode only) the review for a
//! harnx plan; both record the calling session in [`Registrations`], so a later submit can
//! prompt it. `reply` and `resolve` act on submitted comments for linked sessions only, and
//! `feedback` lets a linked session page through submitted plan or diff feedback. Every
//! call needs the session identity the worker attests in [`ToolInvocationContext`];
//! model-supplied arguments never name the session.

mod caller;
mod dispatch;
mod feedback;
mod listing;
mod server;
mod specs;
mod threads;

use caller::Caller;
pub use listing::{render_listing, requested_listing};
pub use server::{scope_from_env, serve, serve_with_http};

use crate::{
    error::{Error, Result},
    local::LocalAccess,
    model::{CompareRequest, LinkedComparison, RepoName, ReviewTarget, Source},
    plan_source::{PlanSource, PlanUrl},
    reviews::{
        registrations::{Registrations, Route},
        ReviewStore,
    },
    Service,
};
use axum::http::StatusCode;
use harnx_runtime::config::LOCAL_CLUSTER_KEY;
use harnx_session_delivery::{capture_route, DeliveryRoute, RouteError};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};

pub const TOOLSET_NAME: &str = "reviews";
const COMMIT_ID_LEN: usize = 40;

/// Handles the toolset shares with the HTTP service.
pub struct ToolDeps {
    pub service: Arc<Service>,
    pub store: Arc<ReviewStore>,
    pub nats: async_nats::Client,
    pub replicas: usize,
    pub retention: Duration,
    /// Local mode: calls report the token check's configuration error until it passes.
    pub local: Option<Arc<LocalAccess>>,
    /// Cluster recorded for sessions held by cluster workers (`--session-cluster`).
    pub session_cluster: Option<String>,
    /// Local mode's plan store. Plan reviews (`link_plan`, and reply and resolve with a
    /// `plan_url`) need it; hosted mode passes `None` and refuses them.
    pub plans: Option<Arc<dyn PlanSource>>,
}

pub struct ReviewTools {
    service: Arc<Service>,
    store: Arc<ReviewStore>,
    registrations: Arc<Registrations>,
    js: async_nats::jetstream::Context,
    local: Option<Arc<LocalAccess>>,
    session_cluster: Option<String>,
    /// Bound on `link`'s GitHub calls; tests shorten it.
    link_deadline: Duration,
    plans: Option<Arc<dyn PlanSource>>,
}

const _: () = assert!(crate::policy::LINK_GITHUB_SECONDS < specs::TOOL_TIMEOUT_SECS);

/// The pushed-head comparison `link` asks for, checked before any lease or GitHub lookup.
fn link_request(args: specs::LinkArgs) -> Result<CompareRequest> {
    let (owner, name) = args
        .repo
        .split_once('/')
        .ok_or(Error::invalid("repo must be owner/name"))?;
    let repo = RepoName::new(owner, name)?;
    if args.head == "WORKTREE" {
        return Err(Error::invalid("reviews_link supports pushed heads only"));
    }
    let request = CompareRequest {
        repo,
        repo_id: None,
        base: args.base,
        merge_base_sha: None,
        head: args.head,
        source: Source::Github,
        base_label: None,
        head_label: None,
    };
    request.validate()?;
    Ok(request)
}

impl ReviewTools {
    /// Opens the registration bucket. Fails if the NATS account can't create or read it.
    pub async fn open(deps: ToolDeps) -> anyhow::Result<Arc<Self>> {
        Self::open_with_link_deadline(
            deps,
            Duration::from_secs(crate::policy::LINK_GITHUB_SECONDS),
        )
        .await
    }

    /// `open` with a different bound on `link`'s GitHub phase.
    pub async fn open_with_link_deadline(
        deps: ToolDeps,
        link_deadline: Duration,
    ) -> anyhow::Result<Arc<Self>> {
        let js = async_nats::jetstream::new(deps.nats);
        let registrations = Registrations::open(&js, deps.replicas, deps.retention)
            .await
            .map_err(|error| {
                anyhow::anyhow!(
                    "open KV bucket {} for reviews tools (needs JetStream KV create and read access): {error}",
                    crate::reviews::registrations::BUCKET
                )
            })?;
        let registrations = Arc::new(registrations);
        // Tools and delivery come together: a session can only link through the tools, and a
        // linked session is only useful if submits reach it.
        deps.store
            .enable_delivery(Arc::new(crate::delivery::Delivery::new(
                Arc::clone(&registrations),
                js.client(),
                deps.replicas,
                deps.service.cache.config().public_base.clone(),
                deps.plans.clone(),
            )));
        Ok(Arc::new(Self {
            service: deps.service,
            store: deps.store,
            registrations,
            js,
            local: deps.local,
            // A blank HARNX_REVIEW_SESSION_CLUSTER means unset, not a cluster named "".
            session_cluster: deps
                .session_cluster
                .filter(|cluster| !cluster.trim().is_empty()),
            link_deadline,
            plans: deps.plans,
        }))
    }

    fn ready(&self) -> Result<()> {
        match &self.local {
            Some(access) => access.actor().map(|_| ()),
            None => Ok(()),
        }
    }

    async fn link(&self, caller: Caller, args: specs::LinkArgs) -> Result<Value> {
        self.ready()?;
        let request = link_request(args)?;
        let (cluster, route) = self.route(&caller.storage_key).await?;
        let session_created_at = self
            .incarnation(&caller.storage_key)
            .await?
            .ok_or_else(session_not_found)?;
        let linked = self.pin_link(request).await?;
        let repository = linked.snapshot.repo.clone();
        let review = self
            .store
            .open_review(&linked.target, &repository, &linked.url)
            .await?;
        let head_sha = linked.snapshot.head_sha;
        let row =
            caller.into_registration(cluster, route, review.review.generation, session_created_at);
        self.registrations.put_for(&linked.target, &row).await?;
        self.service.kick_preparation(&repository);
        Ok(json!({
            "repo": repository,
            "head_sha": head_sha,
            "url": linked.url,
            "generation": row.generation,
        }))
    }

    async fn link_plan(&self, caller: Caller, args: specs::LinkPlanArgs) -> Result<Value> {
        self.ready()?;
        let plans = self.plans.as_ref().ok_or(LOCAL_ONLY)?;
        let plan = PlanUrl::parse(&args.plan_url)?;
        // Only an existing plan gets a review document and a link.
        plans.item(plan.as_cid()).await?;
        let (cluster, route) = self.route(&caller.storage_key).await?;
        let session_created_at = self
            .incarnation(&caller.storage_key)
            .await?
            .ok_or_else(session_not_found)?;
        let target = ReviewTarget::Plan {
            plan_url: plan.to_string(),
        };
        let url = crate::reviews::api::plan::plan_page_url(
            &self.service.cache.config().public_base,
            &plan,
        );
        let review = self.store.open_plan_review(&target, &url).await?;
        let row =
            caller.into_registration(cluster, route, review.review.generation, session_created_at);
        self.registrations.put_for(&target, &row).await?;
        Ok(json!({
            "plan_url": plan.to_string(),
            "url": url,
            "generation": row.generation,
        }))
    }

    /// GitHub is the only slow dependency of `link`. Bounding it below the tool timeout means a
    /// stalled API answers with a clear error before any review or registration is written.
    async fn pin_link(&self, request: CompareRequest) -> Result<LinkedComparison> {
        tokio::time::timeout(self.link_deadline, self.service.pin_from_github(request))
            .await
            .map_err(|_| {
                Error::new(
                    StatusCode::GATEWAY_TIMEOUT,
                    "github_timeout",
                    "GitHub did not answer in time; no review link was created, retry the call",
                )
            })?
    }

    /// Where submit delivery should wake the caller's session, from its worker lease.
    async fn route(&self, storage_key: &str) -> Result<(String, Route)> {
        match capture_route(&self.js, storage_key, self.session_cluster.as_deref()).await {
            Ok(DeliveryRoute::Local { worker_id }) => {
                Ok((LOCAL_CLUSTER_KEY.to_owned(), Route::Local { worker_id }))
            }
            Ok(DeliveryRoute::Cluster { cluster }) => Ok((cluster, Route::Cluster)),
            Err(RouteError::NotLeased) => Err(Error::new(
                StatusCode::CONFLICT,
                "session_not_leased",
                "the calling session holds no worker lease; link from a running harnx session",
            )),
            Err(RouteError::ClusterUnset) => Err(Error::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "session_cluster_unset",
                "harnx-review was started without --session-cluster (HARNX_REVIEW_SESSION_CLUSTER), so it can't link sessions held by cluster workers",
            )),
            Err(RouteError::Unavailable(error)) => {
                eprintln!("harnx-review could not look up a session lease: {error:#}");
                Err(crate::reviews::unavailable())
            }
        }
    }
}

impl ReviewTools {
    /// `created_at` of the session stored under `storage_key`, identifying its incarnation.
    async fn incarnation(
        &self,
        storage_key: &str,
    ) -> Result<Option<chrono::DateTime<chrono::Utc>>> {
        let metadata = harnx_session_delivery::session_metadata(&self.js, storage_key)
            .await
            .map_err(|error| {
                eprintln!("harnx-review could not read session metadata: {error:#}");
                crate::reviews::unavailable()
            })?;
        Ok(metadata.map(|metadata| metadata.created_at))
    }
}

fn session_not_found() -> Error {
    Error::new(
        StatusCode::CONFLICT,
        "session_not_found",
        "the calling session has no session record; link from a running harnx session",
    )
}

const LOCAL_ONLY: Error = Error::new(
    StatusCode::BAD_REQUEST,
    "plan_reviews_unavailable",
    "plan reviews need harnx-review in local mode (--local-mode); this server is hosted",
);

const NOT_LINKED: Error = Error::new(
    StatusCode::FORBIDDEN,
    "session_not_linked",
    "this session is not linked to the current review generation; call reviews_link (or reviews_link_plan) first",
);
