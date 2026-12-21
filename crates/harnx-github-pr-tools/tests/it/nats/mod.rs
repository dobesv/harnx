// SPDX-License-Identifier: MIT OR Apache-2.0

//! Poller and tool tests against a real NATS broker, seeded sessions and leases, the
//! GitHub mock and a manual clock. No worker runs: delivery is checked through the
//! session log and the activation subject (T2 covers a worker picking prompts up).

mod artifacts;
mod leader;
mod lifecycle;
mod poller;
mod pr_read;
mod pr_read_delivery;
mod pr_write;
mod rest_errors;
mod scheduling;
mod server;
mod tools;
mod webhook;

use crate::{
    fetch::world_with,
    mock::{pat_backend, Hit, Mock, Pr, World},
};
use async_nats::jetstream;
use chrono::{DateTime, Utc};
use harnx_blob_store::pr_watches::{
    BranchTarget, PendingBatch, PrWatch, PrWatches, Registration, StoredPrWatch,
};
use harnx_core::session::SessionLogEntry;
use harnx_github::Github;
use harnx_github_pr_tools::{
    config::WatchSettings,
    poller::{leader::Leader, BatchDelivery, PollOutcome, Poller, PollerDeps},
    tools::{download::GithubWeb, GithubAccess, GithubPrTools, ToolDeps},
    watch::{
        watch_client_options, Clock, Cursors, Fetcher, ManualClock, RateLimitPolicy,
        DEFAULT_MIN_REMAINING,
    },
};
use harnx_runtime::{
    config::LOCAL_CLUSTER_KEY,
    nats_lease::{ensure_lease_bucket, LeaseRecord, NatsLeaseConfig},
    nats_session_log::NatsSessionLog,
    nats_session_metadata::SessionMetadataStore,
    session_log_layout::SessionLogLayout,
    NatsSession, NatsSessionConfig, SessionInitializer,
};
use harnx_session_delivery::{
    session_metadata, DeliveryOutcome, DeliveryRoute, DeliveryTarget, SessionDelivery,
};
use harnx_toolset::{SessionRef, ToolInvocation, ToolInvocationContext, ToolInvokeError, Toolset};
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

pub const WORKER: &str = "local-ghpr-test";
pub const AGENT: &str = "pantheon/atlas";
pub const PR_URL: &str = "https://github.com/o/r/pull/7";
/// The branch waiting watches follow, and its `head` filter.
pub const BRANCH: &str = "feature-x";
pub const HEAD: &str = "o:feature-x";

/// A session the tests act for.
#[derive(Clone, Debug)]
pub struct Session {
    pub storage_key: String,
    pub session_id: String,
}

pub struct Env {
    _server: harnx_test_bins::NatsServerHandle,
    pub client: async_nats::Client,
    pub js: jetstream::Context,
    pub mock: Mock,
    pub clock: Arc<ManualClock>,
    pub settings: WatchSettings,
    pub watches: PrWatches,
    pub tools: GithubPrTools,
    pub poller: Poller,
    access: GithubAccess,
}

impl Env {
    /// A broker and a mock serving open PR `o/r#7`.
    pub async fn start() -> Self {
        Self::with_mock(Mock::start(world_with(Pr::open("o", "r"))).await).await
    }

    pub async fn with_hook(
        world: World,
        hook: impl Fn(&Hit) -> Option<axum::response::Response> + Send + Sync + 'static,
    ) -> Self {
        Self::with_mock(Mock::with_hook(world, hook).await).await
    }

    pub async fn with_mock(mock: Mock) -> Self {
        let server = harnx_test_bins::spawn_nats_server()
            .await
            .unwrap()
            .expect("nats-server must be on PATH for harnx-github-pr-tools broker tests");
        let client = async_nats::connect(server.url()).await.unwrap();
        let js = jetstream::new(client.clone());
        let clock = Arc::new(ManualClock::starting_at(chrono::Utc::now()));
        let policy = Arc::new(RateLimitPolicy::new(clock.clone(), DEFAULT_MIN_REMAINING));
        let github = Arc::new(
            Github::new(
                pat_backend(),
                watch_client_options(mock.api(), policy.clone()),
            )
            .unwrap(),
        );
        let access = GithubAccess {
            fetcher: Arc::new(Fetcher::new(github.clone(), policy.clone())),
            github,
            policy,
        };
        let settings = WatchSettings::default();
        let watches = PrWatches::ensure(&js, 1).await.unwrap();
        let mut env = Self {
            _server: server,
            tools: GithubPrTools::new(None),
            poller: Self::poller_for(&client, &access, clock.clone(), settings),
            client,
            js,
            mock,
            clock,
            settings,
            watches,
            access,
        };
        env.tools = env.tools_with(Some(env.access.clone()), None);
        env
    }

    fn poller_for(
        client: &async_nats::Client,
        access: &GithubAccess,
        clock: Arc<ManualClock>,
        settings: WatchSettings,
    ) -> Poller {
        let delivery = Arc::new(SessionDelivery::new(client.clone(), 1));
        Self::poller_delivering(client, access, clock, settings, delivery)
    }

    fn poller_delivering(
        client: &async_nats::Client,
        access: &GithubAccess,
        clock: Arc<dyn Clock>,
        settings: WatchSettings,
        delivery: Arc<dyn BatchDelivery>,
    ) -> Poller {
        let js = jetstream::new(client.clone());
        Poller::new(PollerDeps {
            watches: PrWatches::new(&js),
            delivery,
            fetcher: access.fetcher.clone(),
            policy: access.policy.clone(),
            clock,
            settings,
        })
    }

    /// A second poller on the same broker, as another replica would run.
    pub fn another_poller(&self) -> Poller {
        Self::poller_for(
            &self.client,
            &self.access,
            self.clock.clone(),
            self.settings,
        )
    }

    /// Another replica's side of the poller election, waking every `interval`.
    pub fn leader(&self, interval: Duration) -> Leader {
        Leader {
            jetstream: self.js.clone(),
            poller: Arc::new(self.another_poller()),
            lease: NatsLeaseConfig::default(),
            interval,
            standby_retry: Duration::from_millis(100),
        }
    }

    /// Another replica's side of the election whose poller reads time from `clock`.
    pub fn leader_with_clock(&self, clock: Arc<dyn Clock>, interval: Duration) -> Leader {
        let delivery = Arc::new(SessionDelivery::new(self.client.clone(), 1));
        Leader {
            poller: Arc::new(Self::poller_delivering(
                &self.client,
                &self.access,
                clock,
                self.settings,
                delivery,
            )),
            ..self.leader(interval)
        }
    }

    /// A poller that delivers through `delivery`.
    pub fn poller_with(&self, delivery: Arc<dyn BatchDelivery>) -> Poller {
        Self::poller_delivering(
            &self.client,
            &self.access,
            self.clock.clone(),
            self.settings,
            delivery,
        )
    }

    /// Real delivery on this broker.
    pub fn delivery(&self) -> SessionDelivery {
        SessionDelivery::new(self.client.clone(), 1)
    }

    /// Tools with the given credentials and session cluster.
    pub fn tools_with(
        &self,
        github: Option<GithubAccess>,
        session_cluster: Option<&str>,
    ) -> GithubPrTools {
        let web = GithubWeb::new(None, 1).unwrap();
        self.tools_with_web(github, session_cluster, web)
    }

    pub fn tools_with_web(
        &self,
        github: Option<GithubAccess>,
        session_cluster: Option<&str>,
        web: GithubWeb,
    ) -> GithubPrTools {
        GithubPrTools::new(Some(ToolDeps {
            watches: PrWatches::new(&self.js),
            jetstream: self.js.clone(),
            github,
            clock: self.clock.clone(),
            settings: self.settings,
            session_cluster: session_cluster.map(str::to_owned),
            web,
        }))
    }

    /// The credentials the default tools use.
    pub fn tools_access(&self) -> Option<GithubAccess> {
        Some(self.access.clone())
    }

    pub fn now(&self) -> DateTime<Utc> {
        self.clock.now()
    }

    pub fn advance(&self, by: chrono::Duration) {
        self.clock.advance(by);
    }

    /// A session leased by the local test worker.
    pub async fn session(&self) -> Session {
        self.session_leased_by(WORKER).await
    }

    pub async fn session_leased_by(&self, worker_id: &str) -> Session {
        let route = DeliveryRoute::Local {
            worker_id: WORKER.into(),
        };
        let initializer = SessionInitializer::named(AGENT, Default::default())
            .with_log_layout(SessionLogLayout::default())
            .unwrap();
        let session = NatsSession::new(
            NatsSessionConfig {
                cluster: LOCAL_CLUSTER_KEY.to_owned(),
                initializer,
                session_id: None,
                activation_route: route.activation_route(),
            },
            self.client.clone(),
            self.js.clone(),
            harnx_core::abort::create_abort_signal(),
        )
        .await
        .unwrap();
        let storage_key = session.storage_key().to_owned();
        self.lease(&storage_key, worker_id).await;
        let metadata = session_metadata(&self.js, &storage_key)
            .await
            .unwrap()
            .unwrap();
        Session {
            storage_key,
            session_id: metadata.session_id,
        }
    }

    async fn lease(&self, storage_key: &str, worker_id: &str) {
        let config = NatsLeaseConfig::default();
        let leases = ensure_lease_bucket(&self.js, &config).await.unwrap();
        let record = LeaseRecord {
            execution_id: None,
            worker_id: worker_id.to_owned(),
            generation: 1,
            acquired_at: chrono::Utc::now().to_rfc3339(),
            holder: None,
        };
        leases
            .put(
                config.key_for_session(storage_key),
                serde_json::to_vec(&record).unwrap().into(),
            )
            .await
            .unwrap();
    }

    /// Deletes the session's record and creates it again a second later under the same id.
    pub async fn recreate(&self, session: &Session) {
        let mut metadata = session_metadata(&self.js, &session.storage_key)
            .await
            .unwrap()
            .unwrap();
        metadata.created_at += chrono::Duration::seconds(1);
        let store = self.metadata_store().await;
        store
            .purge_session_prefix(&session.storage_key)
            .await
            .unwrap();
        assert!(store.create(&metadata).await.unwrap().is_some());
    }

    /// Deletes the session's record.
    pub async fn purge(&self, session: &Session) {
        self.metadata_store()
            .await
            .purge_session_prefix(&session.storage_key)
            .await
            .unwrap();
    }

    async fn metadata_store(&self) -> SessionMetadataStore {
        SessionMetadataStore::ensure(&self.js, 1).await.unwrap()
    }

    pub async fn call(
        &self,
        session: &Session,
        tool: &str,
        args: Value,
    ) -> Result<Value, ToolInvokeError> {
        call(&self.tools, session, tool, args).await
    }

    /// `watch_pull_request` for `o/r#7`, which must succeed.
    pub async fn watch(&self, session: &Session) -> Value {
        self.call(
            session,
            "watch_pull_request",
            serde_json::json!({ "pr_url": PR_URL }),
        )
        .await
        .unwrap()
    }

    /// Every stored watch.
    pub async fn stored(&self) -> Vec<StoredPrWatch> {
        self.watches.list_all().await.unwrap()
    }

    /// The only stored watch.
    pub async fn only(&self) -> StoredPrWatch {
        let mut all = self.stored().await;
        assert_eq!(all.len(), 1, "{all:#?}");
        all.remove(0)
    }

    pub async fn wake(&self) -> Vec<PollOutcome> {
        outcomes(&self.poller).await
    }

    /// Admission ids and texts of the user messages in the session's log.
    pub async fn prompts(&self, session: &Session) -> Vec<(String, String)> {
        let entries = NatsSessionLog::new(self.js.clone(), &session.storage_key)
            .load_events_latest_async()
            .await
            .unwrap();
        entries
            .into_iter()
            .filter_map(|(_, entry)| match entry {
                SessionLogEntry::Message {
                    id: Some(id),
                    role,
                    content,
                    ..
                } if role.is_user() => Some((id, content.to_text())),
                _ => None,
            })
            .collect()
    }

    /// The local worker's activation subject.
    pub async fn subscribe_notify(&self) -> async_nats::Subscriber {
        let subject = format!("session_scope.{LOCAL_CLUSTER_KEY}.workers.{WORKER}.sessions.notify");
        let subscriber = self.client.subscribe(subject).await.unwrap();
        self.client.flush().await.unwrap();
        subscriber
    }

    /// Adds an issue comment to the PR.
    pub fn comment(&self, id: u64, body: &str) {
        self.mock
            .world()
            .prs
            .get_mut("o/r")
            .unwrap()
            .push("issue-comments", crate::mock::comment(id, body));
    }
}

/// Branch watches waiting for their pull request.
impl Env {
    /// Stores a watch on `o:feature-x` into `o/r` (into `base` only, when set) that
    /// waits for its pull request and is due now, as branch registration leaves it.
    pub async fn wait_for_branch(&self, session: &Session, base: Option<&str>) -> StoredPrWatch {
        let metadata = session_metadata(&self.js, &session.storage_key)
            .await
            .unwrap()
            .unwrap();
        let now = self.now();
        let route = DeliveryRoute::Local {
            worker_id: WORKER.into(),
        };
        let registration = Registration {
            storage_key: session.storage_key.clone(),
            session_id: session.session_id.clone(),
            agent: Some(AGENT.into()),
            session_created_at: metadata.created_at,
            owner: "o".into(),
            repo: "r".into(),
            branch: Some(BranchTarget {
                head_owner: "o".into(),
                branch: BRANCH.into(),
                base: base.map(str::to_owned),
            }),
            number: None,
            pr_url: None,
            route: serde_json::to_value(route).unwrap(),
            now,
            expires_at: now + self.settings.ttl,
            cursors: serde_json::to_value(Cursors::default()).unwrap(),
            next_poll_at: now,
        };
        self.watches
            .upsert_registration(&registration)
            .await
            .unwrap()
            .stored
    }

    /// Lists pull request `number` as open from `o:feature-x` into `base`. Only #7 has
    /// a snapshot behind it.
    pub fn open_pull(&self, number: u64, base: &str) {
        self.mock
            .world()
            .open_by_head
            .entry(HEAD.into())
            .or_default()
            .push(serde_json::json!({
                "number": number,
                "html_url": format!("https://github.com/o/r/pull/{number}"),
                "state": "open",
                "head": {"sha": crate::mock::SHA},
                "base": {"ref": base},
            }));
    }

    /// The branch lookups the mock answered.
    pub fn lookups(&self) -> Vec<Hit> {
        self.mock
            .hits()
            .into_iter()
            .filter(|hit| hit.route() == "repos/o/r/pulls")
            .collect()
    }
}

impl Env {
    /// Stages `text` as the only watch's pending batch, as a wake does right before
    /// delivering, and returns the staged record.
    pub async fn stage(&self, text: &str, next_poll_at_after: DateTime<Utc>) -> StoredPrWatch {
        let stored = self.only().await;
        let mut watch = stored.watch.clone();
        watch.pending = Some(PendingBatch {
            batch_seq: watch.batch_seq,
            text: text.into(),
            cursors_after: watch.cursors.clone(),
            terminal: false,
            last_activity_at_after: self.now(),
            next_poll_at_after,
        });
        let revision = self
            .watches
            .update_checked(&watch, stored.revision)
            .await
            .unwrap();
        StoredPrWatch { watch, revision }
    }

    /// Appends the staged batch to the session without committing it, as a poller that
    /// crashed between the two would leave it.
    pub async fn append_without_commit(&self, watch: &PrWatch) {
        let pending = watch.pending.as_ref().expect("a staged batch");
        let PrWatch {
            storage_key,
            session_id,
            agent,
            session_created_at,
            route,
            ..
        } = watch.clone();
        let target = DeliveryTarget {
            storage_key,
            session_id,
            agent,
            session_created_at,
            route: serde_json::from_value(route).unwrap(),
        };
        let outcome = SessionDelivery::new(self.client.clone(), 1)
            .deliver_text(&target, &admission(watch, pending.batch_seq), &pending.text)
            .await
            .unwrap();
        assert!(
            matches!(outcome, DeliveryOutcome::Enqueued { .. }),
            "{outcome:?}"
        );
    }
}

/// The admission id the poller uses for `watch`'s batch `seq`.
pub fn admission(watch: &PrWatch, seq: u64) -> String {
    format!("ghpr-watch-{}-{seq}", watch.generation)
}

pub async fn outcomes(poller: &Poller) -> Vec<PollOutcome> {
    poller
        .wake()
        .await
        .unwrap()
        .into_iter()
        .map(|(_, outcome)| outcome)
        .collect()
}

pub fn context(session: &Session) -> ToolInvocationContext {
    ToolInvocationContext {
        invoking_session_id: Some(session.storage_key.clone()),
        invoking_session: Some(SessionRef {
            agent: Some(AGENT.into()),
            session_id: session.session_id.clone(),
        }),
        ..Default::default()
    }
}

pub async fn call(
    tools: &GithubPrTools,
    session: &Session,
    tool: &str,
    args: Value,
) -> Result<Value, ToolInvokeError> {
    tools
        .invoke_with_context(ToolInvocation {
            tool: tool.into(),
            args,
            context: context(session),
            cancel: CancellationToken::new(),
        })
        .await
}

/// The recoverable error message of a failed call.
pub fn message(result: Result<Value, ToolInvokeError>) -> String {
    match result {
        Err(ToolInvokeError::Recoverable(message)) => message,
        other => panic!("expected a recoverable error, got {other:?}"),
    }
}

/// Whether `subscriber` receives a message soon.
pub async fn notified(subscriber: &mut async_nats::Subscriber) -> bool {
    use futures_util::StreamExt;
    // Only positive checks use this, so a generous bound costs nothing on a fast run
    // and keeps a starved CI runner from reading slowness as a missing activation.
    tokio::time::timeout(Duration::from_secs(60), subscriber.next())
        .await
        .ok()
        .flatten()
        .is_some()
}
