// SPDX-License-Identifier: MIT OR Apache-2.0

//! An agent session that reads and answers hosted review feedback through the `reviews`
//! tools, the way a harnx worker does once its session is linked.
//!
//! The agent opens its own NATS connection and `ReviewStore`, so its writes reach the browser
//! replicas only through JetStream. Its session is seeded in the session KV, and each call
//! writes the session's registration for the review generation it names, standing in for a
//! `reviews_link` call (which needs a worker lease and a GitHub pin).

#![allow(dead_code)]

use std::{sync::Arc, time::Duration};

use harnx_core::session::SessionLogEntry;
use harnx_review::{
    access::AccessMode,
    model::ReviewTarget,
    plan_source::{NatsPlanSource, PlanSource},
    reviews::{
        registrations::{Registration, Registrations, Route},
        ReviewPolicy, ReviewStore,
    },
    tools::{ReviewTools, ToolDeps},
    Service,
};
use harnx_runtime::{
    nats_lease::{LeaseRecord, NatsLeaseConfig},
    nats_session_log::NatsSessionLog,
    nats_session_metadata::{SessionAgentSource, SessionMetadataStore},
    NatsSession, NatsSessionConfig, SessionActivationRoute, SessionInitializer,
};
use harnx_toolset::{SessionRef, ToolInvocation, ToolInvocationContext, Toolset};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

const AGENT: &str = "pantheon/atlas";
const SESSION_ID: &str = "abc123";
const CLUSTER: &str = "review-agents";
const WORKER_ID: &str = "review-agent-worker";
const RETENTION: Duration = Duration::from_secs(30 * 86400);

/// The principal agent replies are stored under.
pub const AGENT_PRINCIPAL: &str = "harnx.pantheon.atlas.abc123";

pub struct ReviewAgent {
    js: async_nats::jetstream::Context,
    tools: Arc<ReviewTools>,
    store: Arc<ReviewStore>,
    registrations: Registrations,
    storage_key: String,
    session_created_at: chrono::DateTime<chrono::Utc>,
}

impl ReviewAgent {
    /// Seeds an agent session and opens the tools against `service`'s GitHub view. `policy`
    /// must match the replicas' review buckets.
    pub async fn start(
        nats_url: &str,
        service: Arc<Service>,
        access: AccessMode,
        policy: ReviewPolicy,
    ) -> anyhow::Result<Self> {
        let js = async_nats::jetstream::new(async_nats::connect(nats_url).await?);
        let store = ReviewStore::open(&js, 1, policy).await?;
        let plans = Arc::new(NatsPlanSource::new(js));
        Self::start_over(nats_url, service, access, store, plans).await
    }

    /// [`Self::start`] with the reviews in `store`. Its session and registrations stay in NATS.
    pub async fn start_over(
        nats_url: &str,
        service: Arc<Service>,
        access: AccessMode,
        store: Arc<ReviewStore>,
        plans: Arc<dyn PlanSource>,
    ) -> anyhow::Result<Self> {
        let client = async_nats::connect(nats_url).await?;
        let js = async_nats::jetstream::new(client.clone());
        let tools = ReviewTools::open(ToolDeps {
            service,
            store: Arc::clone(&store),
            nats: client.clone(),
            replicas: 1,
            retention: RETENTION,
            access,
            session_cluster: Some(CLUSTER.into()),
            plans,
        })
        .await?;
        let session = NatsSession::new(
            NatsSessionConfig {
                cluster: CLUSTER.into(),
                initializer: SessionInitializer::for_agent(
                    SessionAgentSource::Named { name: AGENT.into() },
                    Default::default(),
                ),
                session_id: None,
                activation_route: SessionActivationRoute::ClusterShared,
            },
            client,
            js.clone(),
            harnx_core::abort::create_abort_signal(),
        )
        .await?;
        let storage_key = session.storage_key().to_owned();
        let session_created_at = SessionMetadataStore::ensure(&js, 1)
            .await?
            .get(&storage_key)
            .await?
            .ok_or_else(|| anyhow::anyhow!("seeded session has no metadata"))?
            .metadata
            .created_at;
        let registrations = Registrations::open(&js, 1, RETENTION).await?;
        Ok(Self {
            js,
            tools,
            store,
            registrations,
            storage_key,
            session_created_at,
        })
    }

    /// Records this session as linked to the commit review at `generation`.
    pub async fn register(&self, repo_id: u64, head_sha: &str, generation: &str) {
        let target = ReviewTarget::Commit {
            repo_id,
            head_sha: head_sha.into(),
        };
        self.register_for(&target, generation).await;
    }

    /// Records this session as linked to the review of `target` at `generation`.
    pub async fn register_for(&self, target: &ReviewTarget, generation: &str) {
        let row = Registration {
            v: 1,
            storage_key: self.storage_key.clone(),
            session_id: SESSION_ID.into(),
            agent: Some(AGENT.into()),
            cluster: CLUSTER.into(),
            route: Route::Cluster,
            generation: generation.into(),
            session_created_at: self.session_created_at,
            registered_at: chrono::Utc::now().to_rfc3339(),
        };
        self.registrations
            .put_for(target, &row)
            .await
            .expect("write agent registration");
    }

    /// The stored generation of the commit review, if one exists.
    pub async fn generation(&self, repo_id: u64, head_sha: &str) -> Option<String> {
        let target = ReviewTarget::Commit {
            repo_id,
            head_sha: head_sha.into(),
        };
        self.store
            .read(&target)
            .await
            .expect("read review")
            .map(|version| version.review.generation)
    }

    /// Calls `tool` on the commit review. `args` gains `repo_id` and `head_sha`, and a
    /// `generation` (the stored one) when it has none. The session is registered at that
    /// generation first. Tool errors come back as their `code: message` text.
    pub async fn call(
        &self,
        repo_id: u64,
        head_sha: &str,
        tool: &str,
        mut args: Value,
    ) -> Result<Value, String> {
        let generation = match args["generation"].as_str() {
            Some(generation) => generation.to_owned(),
            None => self
                .generation(repo_id, head_sha)
                .await
                .ok_or_else(|| "no review document".to_owned())?,
        };
        args["repo_id"] = json!(repo_id);
        args["head_sha"] = json!(head_sha);
        args["generation"] = json!(generation);
        self.register(repo_id, head_sha, &generation).await;
        self.invoke(tool, args).await
    }

    /// `reviews_feedback` on the commit review with extra `args` (`comment_id`, `byte_offset`,
    /// `revision`). A head with no review document answers `review_exists: false`, since an
    /// agent can't be linked to a review that doesn't exist.
    pub async fn feedback(
        &self,
        repo_id: u64,
        head_sha: &str,
        args: Value,
    ) -> Result<Value, String> {
        if self.generation(repo_id, head_sha).await.is_none() {
            return Ok(json!({"review_exists": false, "ready": false, "comments": []}));
        }
        let args = if args.is_null() { json!({}) } else { args };
        self.call(repo_id, head_sha, "feedback", args).await
    }

    /// The review prompts in the session's log, oldest first.
    pub async fn review_prompts(&self) -> Vec<String> {
        let log = NatsSessionLog::new(self.js.clone(), &self.storage_key);
        let entries = log.load_events_latest_async().await.expect("read session");
        let prompts = entries.into_iter().filter_map(|(_, entry)| match entry {
            SessionLogEntry::Message { id, content, .. } => {
                id?.starts_with("review-v1-").then(|| content.to_text())
            }
            _ => None,
        });
        prompts.collect()
    }

    /// `reviews_link_plan` on `plan_url`. The session takes a worker lease first: linking
    /// records where submit delivery wakes it, and only a leased session has a route.
    pub async fn link_plan(&self, plan_url: &str) -> Result<Value, String> {
        self.lease().await.map_err(|error| format!("{error:#}"))?;
        self.invoke("link_plan", json!({ "plan_url": plan_url }))
            .await
    }

    async fn lease(&self) -> anyhow::Result<()> {
        let config = NatsLeaseConfig::default();
        let leases = self
            .js
            .create_key_value(async_nats::jetstream::kv::Config {
                bucket: config.bucket.clone(),
                ..Default::default()
            })
            .await?;
        let record = LeaseRecord {
            execution_id: None,
            worker_id: WORKER_ID.to_owned(),
            generation: 1,
            acquired_at: chrono::Utc::now().to_rfc3339(),
            holder: None,
        };
        leases
            .put(
                config.key_for_session(&self.storage_key),
                serde_json::to_vec(&record)?.into(),
            )
            .await?;
        Ok(())
    }

    pub async fn invoke(&self, tool: &str, args: Value) -> Result<Value, String> {
        self.tools
            .invoke_with_context(ToolInvocation {
                tool: tool.to_owned(),
                args,
                context: ToolInvocationContext {
                    invoking_session_id: Some(self.storage_key.clone()),
                    invoking_session: Some(SessionRef {
                        agent: Some(AGENT.into()),
                        session_id: SESSION_ID.into(),
                    }),
                    ..Default::default()
                },
                cancel: CancellationToken::new(),
            })
            .await
            .map_err(|error| error.to_string())
    }
}

impl Drop for ReviewAgent {
    fn drop(&mut self) {
        self.store.events.stop();
    }
}
