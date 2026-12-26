// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `reviews` toolset, hosted in-process over the harnx tool protocol.
//!
//! `link` opens the review for a pushed head and `link_plan` the review for a harnx plan; both
//! record the calling session in [`Registrations`], so a later submit can prompt it. `reply`
//! and `resolve` act on submitted comments for linked sessions only, and `feedback` lets a
//! linked session page through submitted plan or diff feedback. Every call needs the session
//! identity the worker attests in [`ToolInvocationContext`]; model-supplied arguments never name
//! the session.
//!
//! [`ReviewTools::open_standalone`] serves the same tools to one MCP client without harnx or
//! NATS. That client is the session, and it waits for feedback instead of being prompted.

mod caller;
mod dispatch;
mod feedback;
mod host;
mod listing;
mod mcp;
mod server;
mod specs;
mod standalone;
mod threads;

use caller::Caller;
use host::{HarnxHost, SessionHost};
pub use listing::{render_listing, requested_listing};
pub use mcp::{serve_mcp, serve_stdio};
pub use server::{scope_from_env, serve, serve_with_http, HttpListener};
use standalone::Standalone;
pub use standalone::{StandaloneDeps, StandaloneHost, WaitLinks};

use crate::{
    access::AccessMode,
    error::{Error, Result},
    model::{CompareRequest, LinkedComparison, RepoName, ReviewTarget, Source},
    plan_source::{PlanSource, PlanUrl},
    reviews::{model::ReviewVersion, registrations::Registrations, ReviewStore},
    Service,
};
use anyhow::Context;
use axum::http::StatusCode;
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
    /// The server's access mode: in local mode, calls report the token check's configuration
    /// error until it passes.
    pub access: AccessMode,
    /// Cluster recorded for sessions held by cluster workers (`--session-cluster`).
    pub session_cluster: Option<String>,
    /// The plan store plan reviews read (`link_plan`, delivery, and reply and resolve with a
    /// `plan_url`).
    pub plans: Arc<dyn PlanSource>,
}

pub struct ReviewTools {
    service: Arc<Service>,
    store: Arc<ReviewStore>,
    registrations: Arc<Registrations>,
    host: Arc<dyn SessionHost>,
    access: AccessMode,
    /// Bound on `link`'s GitHub calls; tests shorten it.
    link_deadline: Duration,
    plans: Arc<dyn PlanSource>,
    /// Set when the tools serve one MCP client instead of harnx sessions.
    standalone: Option<Standalone>,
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
            host: Arc::new(HarnxHost::new(js, deps.session_cluster)),
            access: deps.access,
            link_deadline,
            plans: deps.plans,
            standalone: None,
        }))
    }

    /// The tools for one MCP client: links are kept in the file store's `registrations`
    /// bucket, and no delivery is enabled. Fails if a path in `deps.waits` isn't UTF-8.
    pub fn open_standalone(deps: StandaloneDeps) -> anyhow::Result<Arc<Self>> {
        let waits = deps.waits.checked()?;
        let registrations = Registrations::open_files(&deps.files)
            .context("open the review store's session links for reviews tools")?;
        Ok(Arc::new(Self {
            service: deps.service,
            store: deps.store,
            registrations: Arc::new(registrations),
            host: deps.host.clone(),
            access: deps.access,
            link_deadline: Duration::from_secs(crate::policy::LINK_GITHUB_SECONDS),
            plans: deps.plans,
            standalone: Some(Standalone {
                host: deps.host,
                file_plans: deps.file_plans,
                plan_roots: deps.plan_roots,
                waits,
            }),
        }))
    }

    fn ready(&self) -> Result<()> {
        self.access.ready()
    }

    async fn link(&self, caller: Caller, args: specs::LinkArgs) -> Result<Value> {
        self.ready()?;
        let request = link_request(args)?;
        let (cluster, route) = self.host.route(&caller).await?;
        let session_created_at = self
            .host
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
        let row = caller.into_registration(
            cluster,
            route,
            review.review.generation.clone(),
            session_created_at,
        );
        self.registrations.put_for(&linked.target, &row).await?;
        self.service.kick_preparation(&repository);
        let result = json!({
            "repo": repository,
            "head_sha": head_sha,
            "url": linked.url,
            "generation": row.generation,
        });
        self.link_result(result, &linked.target, &review)
    }

    async fn link_plan(&self, caller: Caller, plan: PlanUrl) -> Result<Value> {
        // Only an existing plan gets a review document and a link.
        self.plans.item(plan.as_cid()).await?;
        let (cluster, route) = self.host.route(&caller).await?;
        let session_created_at = self
            .host
            .incarnation(&caller.storage_key)
            .await?
            .ok_or_else(session_not_found)?;
        let target = ReviewTarget::Plan {
            plan_url: plan.to_string(),
        };
        let base = &self.service.cache.config().public_base;
        let page = crate::reviews::api::plan::plan_page_url(base, &plan);
        let review = self.store.open_plan_review(&target, &page).await?;
        // The token goes only into this result: the review document's URL, page links and
        // feedback all carry the bare page URL.
        let token = review
            .review
            .access_token
            .as_ref()
            .ok_or(Error::internal())?;
        let url = crate::reviews::api::plan::plan_link_url(base, &plan, token);
        let row = caller.into_registration(
            cluster,
            route,
            review.review.generation.clone(),
            session_created_at,
        );
        self.registrations.put_for(&target, &row).await?;
        let result = json!({
            "plan_url": plan.to_string(),
            "url": url,
            "generation": row.generation,
        });
        self.link_result(result, &target, &review)
    }

    /// `result`, which links `target`, with how to wait for feedback if the session has to.
    fn link_result(
        &self,
        mut result: Value,
        target: &ReviewTarget,
        review: &ReviewVersion,
    ) -> Result<Value> {
        if let Some(standalone) = &self.standalone {
            standalone.waits.add_to(&mut result, target, review)?;
        }
        Ok(result)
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
}

fn session_not_found() -> Error {
    Error::new(
        StatusCode::CONFLICT,
        "session_not_found",
        "the calling session has no session record; link from a running harnx session",
    )
}

const NOT_LINKED: Error = Error::new(
    StatusCode::FORBIDDEN,
    "session_not_linked",
    "this session is not linked to the current review generation; call reviews_link (or reviews_link_plan) first",
);
