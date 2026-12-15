// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `reviews` toolset, hosted in-process over the harnx tool protocol.
//!
//! `link` opens the review for a pushed head and records the calling session in
//! [`Registrations`], so a later submit can prompt it. `reply` and `resolve` act on submitted
//! comments for linked sessions only. Every call needs the session identity the worker attests in
//! [`ToolInvocationContext`]; model-supplied arguments never name the session.

mod caller;
mod dispatch;
mod listing;
mod server;
mod specs;

use caller::{principal, Caller};
pub use listing::{render_listing, requested_listing};
pub use server::{scope_from_env, serve, serve_with_http};

use crate::{
    error::{Error, Result},
    local::LocalAccess,
    model::{CompareRequest, RepoName, ReviewTarget, Source},
    reviews::{
        model::{AddReply, ReviewAuthor, SetCompleted},
        registrations::{Registrations, Route},
        ReviewStore,
    },
    Service,
};
use async_nats::jetstream::context::GetStreamErrorKind;
use axum::http::StatusCode;
use harnx_runtime::{
    config::LOCAL_CLUSTER_KEY,
    nats_lease::{LeaseRecord, NatsLeaseConfig},
};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};

pub const TOOLSET_NAME: &str = "reviews";
/// Prefix of the worker ids frontend-local workers take (`LocalWorkerRoute::new` in
/// harnx-runtime); their sessions are woken on the worker's own subject.
const LOCAL_WORKER_PREFIX: &str = "local-";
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
}

pub struct ReviewTools {
    service: Arc<Service>,
    store: Arc<ReviewStore>,
    registrations: Arc<Registrations>,
    js: async_nats::jetstream::Context,
    local: Option<Arc<LocalAccess>>,
    session_cluster: Option<String>,
}

impl ReviewTools {
    /// Opens the registration bucket. Fails if the NATS account can't create or read it.
    pub async fn open(deps: ToolDeps) -> anyhow::Result<Arc<Self>> {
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
        let (owner, name) = args
            .repo
            .split_once('/')
            .ok_or(Error::invalid("repo must be owner/name"))?;
        let repo = RepoName::new(owner, name)?;
        if args.head == "WORKTREE" {
            return Err(Error::invalid("reviews_link supports pushed heads only"));
        }
        let (cluster, route) = self.route(&caller.storage_key).await?;
        let session_created_at = self
            .incarnation(&caller.storage_key)
            .await?
            .ok_or_else(|| {
                Error::new(
                    StatusCode::CONFLICT,
                    "session_not_found",
                    "the calling session has no session record; call reviews_link from a running harnx session",
                )
            })?;
        let repository = self
            .service
            .github
            .authorize(&repo, Some(&args.head))
            .await?;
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
        let comparison = self.service.compare(request, repository.id).await?;
        let review = self
            .store
            .open_review(&comparison.target, &repository, &comparison.url)
            .await?;
        let head_sha = comparison.snapshot.head_sha;
        let row =
            caller.into_registration(cluster, route, review.review.generation, session_created_at);
        self.registrations
            .put(repository.id, &head_sha, &row)
            .await?;
        Ok(json!({
            "repo": repository,
            "head_sha": head_sha,
            "url": comparison.url,
            "generation": row.generation,
        }))
    }

    /// Where submit delivery should wake the caller's session, from its worker lease.
    async fn route(&self, storage_key: &str) -> Result<(String, Route)> {
        let config = NatsLeaseConfig::default();
        let no_lease = Error::new(
            StatusCode::CONFLICT,
            "session_not_leased",
            "the calling session holds no worker lease; call reviews_link from a running harnx session",
        );
        let lookup_failed = |error: &dyn std::fmt::Display| {
            eprintln!(
                "harnx-review could not open KV bucket {} to look up a session lease: {error}",
                config.bucket
            );
            crate::reviews::unavailable()
        };
        // No bucket means no worker has ever leased a session on this NATS; any other failure
        // (permissions, broker) is reported as unavailable, not as a missing lease.
        if let Err(error) = self.js.get_stream(format!("KV_{}", config.bucket)).await {
            return Err(match error.kind() {
                GetStreamErrorKind::JetStream(api)
                    if api.error_code() == async_nats::jetstream::ErrorCode::STREAM_NOT_FOUND =>
                {
                    no_lease
                }
                _ => lookup_failed(&error),
            });
        }
        let leases = self
            .js
            .get_key_value(&config.bucket)
            .await
            .map_err(|error| lookup_failed(&error))?;
        let value = leases
            .get(config.key_for_session(storage_key))
            .await
            .map_err(|error| {
                eprintln!("harnx-review could not read a session lease: {error}");
                crate::reviews::unavailable()
            })?
            .ok_or(no_lease)?;
        let lease: LeaseRecord =
            serde_json::from_slice(&value).map_err(|_| crate::reviews::unavailable())?;
        if lease.worker_id.starts_with(LOCAL_WORKER_PREFIX) {
            return Ok((
                LOCAL_CLUSTER_KEY.to_owned(),
                Route::Local {
                    worker_id: lease.worker_id,
                },
            ));
        }
        let cluster = self.session_cluster.clone().ok_or(Error::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "session_cluster_unset",
            "harnx-review was started without --session-cluster (HARNX_REVIEW_SESSION_CLUSTER), so it can't link sessions held by cluster workers",
        ))?;
        Ok((cluster, Route::Cluster))
    }

    /// The review target for a linked session, after checking the row and repository access.
    async fn linked(&self, caller: &Caller, thread: &specs::ThreadArgs) -> Result<ReviewTarget> {
        self.ready()?;
        if thread.head_sha.len() != COMMIT_ID_LEN
            || !thread.head_sha.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(Error::invalid("head_sha must be a 40-character commit id"));
        }
        let head_sha = thread.head_sha.to_ascii_lowercase();
        let row = self
            .registrations
            .get(thread.repo_id, &head_sha, &caller.storage_key)
            .await?
            .filter(|row| row.generation == thread.generation)
            .ok_or_else(not_linked)?;
        let target = ReviewTarget::Commit {
            repo_id: thread.repo_id,
            head_sha: head_sha.clone(),
        };
        let current = self.store.read(&target).await?;
        if current.is_none_or(|review| review.review.generation != row.generation) {
            return Err(not_linked());
        }
        // A session deleted and recreated under the same id is a different session.
        let incarnation = self.incarnation(&row.storage_key).await?;
        if incarnation != Some(row.session_created_at) {
            return Err(not_linked());
        }
        self.service
            .github
            .authorize_id_with_token(thread.repo_id, Some(&head_sha), None)
            .await?;
        Ok(target)
    }

    async fn reply(&self, caller: &Caller, args: specs::ReplyArgs) -> Result<Value> {
        let target = self.linked(caller, &args.thread).await?;
        let author = ReviewAuthor::Machine {
            principal: principal(caller),
        };
        let request = AddReply {
            generation: args.thread.generation,
            version: args.thread.version,
            body: args.body,
        };
        let review = self
            .store
            .reply_submitted(&target, &author, &args.thread.comment_id, &request, None)
            .await?;
        let version = review
            .review
            .comments
            .iter()
            .find(|comment| comment.id == args.thread.comment_id)
            .map(|comment| comment.version);
        Ok(json!({"ok": true, "version": version}))
    }

    async fn resolve(&self, caller: &Caller, args: specs::ResolveArgs) -> Result<Value> {
        let target = self.linked(caller, &args.thread).await?;
        let request = SetCompleted {
            generation: args.thread.generation,
            version: args.thread.version,
            completed: args.completed,
        };
        let review = self
            .store
            .complete_submitted(&target, &args.thread.comment_id, &request)
            .await?;
        let version = review
            .review
            .comments
            .iter()
            .find(|comment| comment.id == args.thread.comment_id)
            .map(|comment| comment.version);
        Ok(json!({"ok": true, "version": version}))
    }
}

impl ReviewTools {
    /// `created_at` of the session stored under `storage_key`, identifying its incarnation.
    async fn incarnation(
        &self,
        storage_key: &str,
    ) -> Result<Option<chrono::DateTime<chrono::Utc>>> {
        let metadata = crate::delivery::session_metadata(&self.js, storage_key)
            .await
            .map_err(|error| {
                eprintln!("harnx-review could not read session metadata: {error:#}");
                crate::reviews::unavailable()
            })?;
        Ok(metadata.map(|metadata| metadata.created_at))
    }
}

fn not_linked() -> Error {
    Error::new(
        StatusCode::FORBIDDEN,
        "session_not_linked",
        "this session is not linked to the current review generation; call reviews_link first",
    )
}
