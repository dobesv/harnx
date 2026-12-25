// SPDX-License-Identifier: MIT OR Apache-2.0

//! The in-process `reviews` toolset against a local-mode runtime and its NATS.

pub(super) mod plan;

use super::{instances, review_path, token_file, Local};
use crate::nats_auth::fixture::AuthFixture;
use async_nats::jetstream;
use axum::http::{Method, StatusCode};
use futures_util::TryStreamExt;
use harnx_core::instance::ServerScope;
use harnx_nats_common::connect::NatsConnection;
use harnx_review::{
    auth::config::OAuthProvider,
    reviews::registrations::{Registration, Registrations, Route, BUCKET},
    tools::{self, ReviewTools, ToolDeps},
};
use harnx_runtime::{
    config::LOCAL_CLUSTER_KEY,
    nats_lease::{LeaseRecord, NatsLeaseConfig},
    nats_session_metadata::{SessionAgentSource, SessionMetadataStore},
    NatsSession, NatsSessionConfig, SessionActivationRoute, SessionInitializer,
};
use harnx_toolset::{SessionRef, ToolInvocation, ToolInvocationContext, ToolInvokeError, Toolset};
use serde_json::{json, Value};
use std::{sync::atomic::Ordering, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

pub(super) const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
pub(super) const OTHER_KEY: &str =
    "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
pub(super) const RETENTION: Duration = Duration::from_secs(30 * 86400);

pub(super) struct Harness {
    pub(super) local: Local,
    tools: Arc<ReviewTools>,
    pub(super) js: jetstream::Context,
    pub(super) client: async_nats::Client,
}

impl Harness {
    pub(super) async fn new(f: &AuthFixture, session_cluster: Option<&str>) -> Self {
        let local = Local::start(f, instances(f), token_file(f)).await;
        Self::with_local(f, local, session_cluster).await
    }
    pub(super) async fn with_local(
        f: &AuthFixture,
        local: Local,
        session_cluster: Option<&str>,
    ) -> Self {
        Self::with_link_deadline(f, local, session_cluster, Duration::from_secs(40)).await
    }
    pub(super) async fn with_link_deadline(
        f: &AuthFixture,
        local: Local,
        session_cluster: Option<&str>,
        link_deadline: Duration,
    ) -> Self {
        let client = async_nats::connect(f.nats_url()).await.unwrap();
        let plans = local.runtime.plans.clone();
        let deps = ToolDeps {
            service: Arc::clone(&local.runtime.service),
            store: Arc::clone(&local.runtime.store),
            nats: client.clone(),
            replicas: 1,
            retention: RETENTION,
            access: local.runtime.access.clone(),
            session_cluster: session_cluster.map(str::to_owned),
            plans,
        };
        let tools = ReviewTools::open_with_link_deadline(deps, link_deadline)
            .await
            .unwrap();
        let js = jetstream::new(client.clone());
        Self {
            local,
            tools,
            js,
            client,
        }
    }
    /// A new session of `pantheon/atlas`, woken on `route`. Returns its storage key.
    pub(super) async fn session(&self, cluster: &str, route: SessionActivationRoute) -> String {
        let session = NatsSession::new(
            NatsSessionConfig {
                cluster: cluster.to_owned(),
                initializer: SessionInitializer::for_agent(
                    SessionAgentSource::Named {
                        name: "pantheon/atlas".into(),
                    },
                    Default::default(),
                ),
                session_id: None,
                activation_route: route,
            },
            self.client.clone(),
            self.js.clone(),
            harnx_core::abort::create_abort_signal(),
        )
        .await
        .unwrap();
        session.storage_key().to_owned()
    }
    /// A new local session leased to `worker_id`.
    pub(super) async fn local_session(&self, worker_id: &str) -> String {
        let key = self
            .session(
                LOCAL_CLUSTER_KEY,
                SessionActivationRoute::WorkerTargeted {
                    session_scope: LOCAL_CLUSTER_KEY.into(),
                    worker_id: worker_id.into(),
                },
            )
            .await;
        self.lease(&key, worker_id).await;
        key
    }
    pub(super) async fn lease(&self, storage_key: &str, worker_id: &str) {
        let config = NatsLeaseConfig::default();
        let leases = self
            .js
            .create_key_value(jetstream::kv::Config {
                bucket: config.bucket.clone(),
                ..Default::default()
            })
            .await
            .unwrap();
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
    pub(super) async fn call(
        &self,
        storage_key: &str,
        tool: &str,
        args: Value,
    ) -> Result<Value, ToolInvokeError> {
        self.tools
            .invoke_with_context(ToolInvocation {
                tool: tool.to_owned(),
                args,
                context: context(storage_key),
                cancel: CancellationToken::new(),
            })
            .await
    }
    pub(super) async fn link(&self, storage_key: &str) -> Result<Value, ToolInvokeError> {
        self.call(
            storage_key,
            "link",
            json!({"repo": "owner/repo", "head": "feature/name", "base": "main"}),
        )
        .await
    }
    pub(super) async fn registration(
        &self,
        linked: &Value,
        storage_key: &str,
    ) -> Option<Registration> {
        let registrations = Registrations::open(&self.js, 1, RETENTION).await.unwrap();
        let (repo_id, head_sha) = linked_head(linked);
        registrations
            .get(repo_id, head_sha, storage_key)
            .await
            .unwrap()
    }
    /// Rewrites `storage_key`'s row as if it was linked at an earlier `generation`.
    pub(super) async fn put_stale(&self, linked: &Value, storage_key: &str, generation: &str) {
        let registrations = Registrations::open(&self.js, 1, RETENTION).await.unwrap();
        let mut stale = self.registration(linked, storage_key).await.unwrap();
        stale.generation = generation.into();
        let (repo_id, head_sha) = linked_head(linked);
        registrations.put(repo_id, head_sha, &stale).await.unwrap();
    }
    /// Deletes the session and creates a new one under the same storage key.
    pub(super) async fn recreate_session(&self, storage_key: &str) {
        let store = SessionMetadataStore::ensure(&self.js, 1).await.unwrap();
        let mut metadata = store.get(storage_key).await.unwrap().unwrap().metadata;
        store.purge_session_prefix(storage_key).await.unwrap();
        metadata.created_at += chrono::Duration::seconds(1);
        store.create(&metadata).await.unwrap().unwrap();
    }
    /// Adds a comment through the browser routes, optionally submits it, and returns the
    /// comment id and its version.
    pub(super) async fn comment(&self, submit: bool) -> (String, u64) {
        let comparison = self.local.comment("please fix").await;
        let (status, review) = self.local.get(&review_path(&comparison, "")).await;
        assert_eq!(status, StatusCode::OK, "{review}");
        let comment = review["review"]["comments"][0].clone();
        if submit {
            let request = json!({
                "generation": review["review"]["generation"],
                "expected_revision": review["revision"],
                "selected": [{"id": comment["id"], "content_version": comment["content_version"]}],
            });
            let (status, body) = self
                .local
                .send(
                    Method::POST,
                    &review_path(&comparison, "/submit"),
                    &self.local.write_headers(),
                    request,
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
        }
        (
            comment["id"].as_str().unwrap().to_owned(),
            comment["version"].as_u64().unwrap(),
        )
    }
}

fn context(storage_key: &str) -> ToolInvocationContext {
    ToolInvocationContext {
        invoking_session_id: Some(storage_key.to_owned()),
        invoking_session: Some(SessionRef {
            agent: Some("pantheon/atlas".into()),
            session_id: "abc123".into(),
        }),
        ..Default::default()
    }
}

/// The repository id and head commit a `reviews_link` result names.
pub(super) fn linked_head(linked: &Value) -> (u64, &str) {
    (
        linked["repo"]["id"].as_u64().unwrap(),
        linked["head_sha"].as_str().unwrap(),
    )
}

fn thread(linked: &Value, comment: &str, version: u64) -> Value {
    json!({
        "repo_id": linked["repo"]["id"],
        "head_sha": linked["head_sha"],
        "comment_id": comment,
        "generation": linked["generation"],
        "version": version,
    })
}

pub(super) fn message(result: Result<Value, ToolInvokeError>) -> String {
    match result {
        Err(ToolInvokeError::Recoverable(message)) => message,
        other => panic!("expected a recoverable tool error, got {other:?}"),
    }
}

#[tokio::test]
async fn link_records_the_local_route_and_returns_the_bound_port_url() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let h = Harness::new(&f, None).await;
    h.local.ready().await;
    let key = h.local_session("local-4f6d").await;

    let linked = h.link(&key).await.unwrap();
    assert!(
        linked["url"].as_str().unwrap().starts_with(&h.local.base()),
        "{linked}"
    );
    assert_eq!(
        linked["repo"]["name"],
        json!({"owner": "owner", "name": "repo"})
    );
    let row = h.registration(&linked, &key).await.unwrap();
    assert_eq!(
        row.route,
        Route::Local {
            worker_id: "local-4f6d".into()
        }
    );
    assert_eq!(row.cluster, "__local__");
    assert_eq!(row.session_id, "abc123");
    assert_eq!(row.agent.as_deref(), Some("pantheon/atlas"));
    assert_eq!(row.generation, linked["generation"].as_str().unwrap());

    // Rows expire with review retention.
    let mut stream = h.js.get_stream(format!("KV_{BUCKET}")).await.unwrap();
    let config = stream.info().await.unwrap().config.clone();
    assert_eq!(config.max_age, RETENTION);
    assert_eq!(config.max_messages_per_subject, 1);
}

#[tokio::test]
async fn link_uses_the_session_cluster_for_cluster_workers_and_needs_a_lease() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let h = Harness::new(&f, None).await;
    h.local.ready().await;

    assert!(message(h.link(KEY).await).starts_with("session_not_leased"));
    h.lease(KEY, "worker-7").await;
    assert!(message(h.link(KEY).await).contains("--session-cluster"));

    let clustered = Harness::with_local(
        &f,
        Local::start(&f, instances(&f), token_file(&f)).await,
        Some("prod"),
    )
    .await;
    clustered.local.ready().await;
    // The lease says the worker is a cluster worker, but no session exists yet. Looking it up
    // must not create the session metadata bucket.
    assert!(!sessions_bucket_exists(&clustered.js).await);
    assert!(message(clustered.link(KEY).await).starts_with("session_not_found"));
    assert!(!sessions_bucket_exists(&clustered.js).await);
    let key = clustered
        .session("prod", SessionActivationRoute::ClusterShared)
        .await;
    clustered.lease(&key, "worker-7").await;
    let linked = clustered.link(&key).await.unwrap();
    let row = clustered.registration(&linked, &key).await.unwrap();
    assert_eq!(row.route, Route::Cluster);
    assert_eq!(row.cluster, "prod");
}

#[tokio::test]
async fn a_failed_lease_lookup_is_unavailable_not_a_missing_lease() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let h = Harness::new(&f, None).await;
    h.local.ready().await;
    h.lease(KEY, "worker-7").await;
    // The tools share this connection; once it is closed the lease lookup fails without
    // telling whether the lease bucket exists. `drain` only queues the close, so wait until
    // the connection handler has exited (a drained client never reconnects).
    h.client.drain().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while h.client.flush().await.is_ok() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the drained client should close");
    let error = message(h.link(KEY).await);
    assert!(error.starts_with("review_unavailable"), "{error}");
}

#[tokio::test]
async fn an_unreadable_session_metadata_bucket_is_unavailable_not_a_missing_session() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let h = Harness::new(&f, Some("prod")).await;
    h.local.ready().await;
    // A plain stream squatting on the bucket's stream name: opening it as a KV bucket fails
    // for a reason other than the bucket being absent.
    h.js.create_stream(jetstream::stream::Config {
        name: format!(
            "KV_{}",
            harnx_runtime::nats_session_metadata::SESSION_METADATA_BUCKET
        ),
        subjects: vec!["not-kv.sessions.>".into()],
        ..Default::default()
    })
    .await
    .unwrap();
    h.lease(KEY, "worker-7").await;
    let error = message(h.link(KEY).await);
    assert!(error.starts_with("review_unavailable"), "{error}");
}

async fn sessions_bucket_exists(js: &jetstream::Context) -> bool {
    let name = format!(
        "KV_{}",
        harnx_runtime::nats_session_metadata::SESSION_METADATA_BUCKET
    );
    match js.get_stream(name).await {
        Ok(_) => true,
        Err(error) => match error.kind() {
            jetstream::context::GetStreamErrorKind::JetStream(api)
                if api.error_code() == jetstream::ErrorCode::STREAM_NOT_FOUND =>
            {
                false
            }
            _ => panic!("looking up the session metadata bucket failed: {error}"),
        },
    }
}

#[tokio::test]
async fn calls_without_an_attested_session_are_rejected() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let h = Harness::new(&f, None).await;
    h.lease(KEY, "local-1").await;
    let args = json!({"repo": "owner/repo", "head": "feature/name"});
    let unattested = h
        .tools
        .invoke("link", args.clone(), CancellationToken::new())
        .await;
    assert!(message(unattested).starts_with("session_unattested"));
    let mut partial = context(KEY);
    partial.invoking_session = None;
    let result = h
        .tools
        .invoke_with_context(ToolInvocation {
            tool: "link".into(),
            args,
            context: partial,
            cancel: CancellationToken::new(),
        })
        .await;
    assert!(message(result).starts_with("session_unattested"));
}

#[tokio::test]
async fn missing_token_reports_the_configuration_error() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let missing = Some(f.git.root.path().join("absent-token"));
    let local = Local::start(&f, instances(&f), missing).await;
    local.access().settled().await;
    let h = Harness::with_local(&f, local, None).await;
    h.lease(KEY, "local-1").await;
    let error = message(h.link(KEY).await);
    assert!(error.starts_with("github_token_unavailable"), "{error}");
    assert!(error.contains("HARNX_REVIEW_GITHUB_TOKEN_FILE"), "{error}");
}

#[tokio::test]
async fn reply_returns_the_version_resolve_accepts() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let h = Harness::new(&f, None).await;
    h.local.ready().await;
    let key = h.local_session("local-1").await;
    let linked = h.link(&key).await.unwrap();
    let (comment, version) = h.comment(true).await;

    let mut reply = thread(&linked, &comment, version);
    reply["body"] = json!("fixed in the next commit");
    let replied = h.call(&key, "reply", reply).await.unwrap();
    assert_eq!(replied["ok"], true);
    let new_version = replied["version"].as_u64().unwrap();
    assert!(new_version > version);

    let resolved = h
        .call(&key, "resolve", thread(&linked, &comment, new_version))
        .await
        .unwrap();
    assert_eq!(resolved["ok"], true);

    let (_, review) = h
        .local
        .get(&format!(
            "/api/reviews/{}/{}",
            linked["repo"]["id"],
            linked["head_sha"].as_str().unwrap()
        ))
        .await;
    let stored = &review["review"]["comments"][0];
    assert_eq!(stored["replies"][0]["body"], "fixed in the next commit");
    assert_eq!(
        stored["replies"][0]["author"],
        json!({"kind": "machine", "principal": "harnx.pantheon.atlas.abc123"})
    );
    assert_eq!(stored["completed"], true, "{stored}");
}

#[tokio::test]
async fn reply_and_resolve_need_a_current_registration_and_a_submitted_comment() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let h = Harness::new(&f, None).await;
    h.local.ready().await;
    let key = h.local_session("local-1").await;
    let linked = h.link(&key).await.unwrap();
    let (draft, version) = h.comment(false).await;

    let mut reply = thread(&linked, &draft, version);
    reply["body"] = json!("hi");
    // Another session never linked this review.
    assert!(
        message(h.call(OTHER_KEY, "reply", reply.clone()).await).starts_with("session_not_linked")
    );
    // Drafts are refused by the existing submitted-comment rule.
    assert!(
        message(h.call(&key, "reply", reply.clone()).await).starts_with("comment_not_submitted")
    );
    assert!(message(
        h.call(&key, "resolve", thread(&linked, &draft, version))
            .await
    )
    .starts_with("comment_not_submitted"));

    // A row from an older generation is ignored.
    h.put_stale(&linked, &key, "older-generation").await;
    assert!(message(h.call(&key, "reply", reply.clone()).await).starts_with("session_not_linked"));
    let mut old = reply;
    old["generation"] = json!("older-generation");
    assert!(message(h.call(&key, "reply", old).await).starts_with("session_not_linked"));
}

#[tokio::test]
async fn tools_register_while_the_identity_probe_is_pending() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    f.state.hold_user.store(true, Ordering::SeqCst);
    let local =
        super::Local::start_with(&f, instances(&f), token_file(&f), Duration::from_secs(600)).await;
    let h = Harness::with_local(&f, local, None).await;
    let scope = ServerScope::new();
    let shutdown = CancellationToken::new();
    let server = tokio::spawn(tools::serve(
        h.tools.clone(),
        NatsConnection {
            client: h.client.clone(),
            replicas: 1,
        },
        scope.clone(),
        shutdown.clone(),
    ));
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(registry) =
                h.js.get_key_value(harnx_toolset_server::TOOL_REGISTRY_BUCKET)
                    .await
            {
                let keys: Vec<String> = registry.keys().await.unwrap().try_collect().await.unwrap();
                if keys.iter().any(|key| key.starts_with(&format!("{scope}."))) {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("reviews tools registered while the token check was pending");

    h.lease(KEY, "local-1").await;
    assert!(message(h.link(KEY).await).starts_with("initializing"));
    shutdown.cancel();
    server.await.unwrap().unwrap();
}

#[test]
fn list_tools_reads_the_flags_config_check_passes() {
    use harnx_review::tools::{render_listing, requested_listing};
    use harnx_toolset::listing::ListingFormat;
    let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
    assert!(
        requested_listing(&args(&["harnx-review", "--cache-root", "/x"]))
            .unwrap()
            .is_none()
    );
    let format = requested_listing(&args(&[
        "harnx-review",
        "--list-tools",
        "--format",
        "json",
        "--auth-config",
        "auth.json",
        "--addr",
        "127.0.0.1:0",
    ]))
    .unwrap();
    assert!(matches!(format, Some(ListingFormat::Json)));
    assert!(requested_listing(&args(&["harnx-review", "--list-tools", "--format=yaml"])).is_err());
    let listing: serde_json::Value =
        serde_json::from_str(&render_listing(ListingFormat::Json).unwrap()).unwrap();
    assert_eq!(listing["server"], "reviews");
    let names = listing["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(names, ["link", "link_plan", "reply", "resolve", "feedback"]);
    let schema = |name: &str| {
        listing["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap()["input_schema"]
            .clone()
    };
    assert_eq!(schema("link_plan")["required"], json!(["plan_url"]));
    assert_eq!(schema("feedback")["required"], json!(["generation"]));
    let feedback = listing["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "feedback")
        .unwrap()
        .clone();
    assert_eq!(feedback["read_only_hint"], true, "{feedback}");
    for name in ["reply", "resolve"] {
        let thread = schema(name);
        for target in ["repo_id", "head_sha", "plan_url"] {
            assert!(thread["properties"][target].is_object(), "{name}.{target}");
        }
        let required = thread["required"].as_array().unwrap();
        assert!(!required.contains(&json!("plan_url")) && !required.contains(&json!("repo_id")));
    }
}

#[tokio::test]
async fn deleted_registrations_read_as_absent() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let h = Harness::new(&f, None).await;
    h.local.ready().await;
    let key = h.local_session("local-1").await;
    let linked = h.link(&key).await.unwrap();
    let (repo_id, head_sha) = linked_head(&linked);
    let rows = h.js.get_key_value(BUCKET).await.unwrap();
    rows.delete(Registrations::key(repo_id, head_sha, &key))
        .await
        .unwrap();
    assert!(h.registration(&linked, &key).await.is_none());
    h.link(&key).await.unwrap();
    rows.purge(Registrations::key(repo_id, head_sha, &key))
        .await
        .unwrap();
    assert!(h.registration(&linked, &key).await.is_none());
    let registrations = Registrations::open(&h.js, 1, RETENTION).await.unwrap();
    assert!(registrations
        .list(repo_id, head_sha)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn a_registration_that_cannot_be_read_does_not_hide_the_others() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let h = Harness::new(&f, None).await;
    h.local.ready().await;
    let key = h.local_session("local-1").await;
    let linked = h.link(&key).await.unwrap();
    let (repo_id, head_sha) = linked_head(&linked);
    // A subject the listing finds but whose key the entry read refuses ('!' is legal in a
    // subject, not in a KV key), so that one read fails rather than decoding badly.
    let broken = Registrations::key(repo_id, head_sha, "broken!key");
    h.js.publish(format!("$KV.{BUCKET}.{broken}"), "{}".into())
        .await
        .unwrap()
        .await
        .unwrap();
    let registrations = Registrations::open(&h.js, 1, RETENTION).await.unwrap();
    let rows = registrations.list(repo_id, head_sha).await.unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| row.storage_key.as_str())
            .collect::<Vec<_>>(),
        [key.as_str()]
    );
}

#[tokio::test]
async fn a_recreated_session_does_not_inherit_the_link() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let h = Harness::new(&f, None).await;
    h.local.ready().await;
    let key = h.local_session("local-1").await;
    let linked = h.link(&key).await.unwrap();
    // Recreated before the submit, so the submit's delivery (which skips a recreated
    // session) can't race the purge and recreate.
    h.recreate_session(&key).await;
    let (comment, version) = h.comment(true).await;

    let mut reply = thread(&linked, &comment, version);
    reply["body"] = json!("hi");
    assert!(message(h.call(&key, "reply", reply).await).starts_with("session_not_linked"));
}

#[tokio::test]
async fn a_blank_session_cluster_counts_as_unset() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let h = Harness::new(&f, Some("  ")).await;
    h.local.ready().await;
    h.lease(KEY, "worker-7").await;
    assert!(message(h.link(KEY).await).contains("--session-cluster"));
}

async fn http_server() -> (tokio::net::TcpListener, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/", listener.local_addr().unwrap());
    (listener, base)
}

fn ok_router() -> axum::Router {
    axum::Router::new().route("/", axum::routing::get(|| async { "ok" }))
}

#[tokio::test]
async fn a_tool_server_failure_stops_http_and_is_returned() {
    let (listener, _) = http_server().await;
    let failing = |_stop: CancellationToken| async { Err(anyhow::anyhow!("broker gone")) };
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        tools::serve_with_http(
            vec![tools::HttpListener {
                name: "review",
                listener,
                router: ok_router(),
            }],
            None,
            Some(failing),
            std::future::pending(),
            CancellationToken::new(),
        ),
    )
    .await
    .expect("HTTP stops when the tool server fails");
    let error = format!("{:#}", result.unwrap_err());
    assert!(error.contains("reviews tool server failed"), "{error}");
    assert!(error.contains("broker gone"), "{error}");
}

#[tokio::test]
async fn shutdown_stops_http_then_joins_the_tool_server() {
    let (listener, base) = http_server().await;
    let (signal, shutdown) = tokio::sync::oneshot::channel::<()>();
    let joined = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let tool_joined = joined.clone();
    let tool_server = move |stop: CancellationToken| async move {
        stop.cancelled().await;
        // Deregistration takes a moment; serve must wait for it.
        tokio::time::sleep(Duration::from_millis(200)).await;
        tool_joined.store(true, Ordering::SeqCst);
        Ok(())
    };
    let server = tokio::spawn(tools::serve_with_http(
        vec![tools::HttpListener {
            name: "review",
            listener,
            router: ok_router(),
        }],
        None,
        Some(tool_server),
        async {
            let _ = shutdown.await;
        },
        CancellationToken::new(),
    ));
    let body = reqwest::get(&base).await.unwrap().text().await.unwrap();
    assert_eq!(body, "ok");
    signal.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .expect("serve returns after shutdown")
        .unwrap()
        .unwrap();
    assert!(
        joined.load(Ordering::SeqCst),
        "serve returned before the tool server finished"
    );
}

#[tokio::test]
async fn diff_feedback_pages_one_oversized_thread_and_keeps_drafts_private() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let h = Harness::new(&f, None).await;
    h.local.ready().await;
    let key = h.local_session("local-feedback-reader").await;
    let linked = h.link(&key).await.unwrap();
    let (comment, mut version) = h.comment(true).await;
    let comparison = h.local.comment("private draft").await;
    let path = review_path(&comparison, "");
    let (_, current) = h.local.get(&path).await;
    let (status, response) = h
        .local
        .send(
            Method::POST,
            &review_path(&comparison, "/submit"),
            &h.local.write_headers(),
            json!({"generation": linked["generation"], "expected_revision": current["revision"],
            "selected": [{"id": comment, "content_version": 1}]}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let reply = "é\"\\".repeat(3000);
    for _ in 0..8 {
        let mut args = thread(&linked, &comment, version);
        args["body"] = json!(reply);
        version = h.call(&key, "reply", args).await.unwrap()["version"]
            .as_u64()
            .unwrap();
    }
    let mut args = json!({"repo_id": linked["repo"]["id"], "head_sha": linked["head_sha"], "generation": linked["generation"]});
    let mut recovered = String::new();
    loop {
        let page = h.call(&key, "feedback", args.clone()).await.unwrap();
        assert_eq!(page["format"], "submitted_review_json");
        assert!(serde_json::to_vec(&page).unwrap().len() <= 32 * 1024);
        recovered.push_str(page["text"].as_str().unwrap());
        args["revision"] = page["revision"].clone();
        match page["next_byte_offset"].as_u64() {
            Some(next) => args["byte_offset"] = json!(next),
            None => break,
        }
    }
    assert!(recovered.len() > 64 * 1024);
    let review: Value = serde_json::from_str(&recovered).unwrap();
    assert_eq!(review["comments"].as_array().unwrap().len(), 1);
    let replies = review["comments"][0]["replies"].as_array().unwrap();
    assert_eq!(replies.len(), 8);
    assert!(replies.iter().all(|r| r["body"] == reply));
    assert!(!recovered.contains("private draft"));
    assert!(message(h.call(OTHER_KEY, "feedback", args.clone()).await)
        .starts_with("session_not_linked"));
    let mut resolve = thread(&linked, &comment, version);
    resolve["completed"] = json!(true);
    h.call(&key, "resolve", resolve).await.unwrap();
    assert!(message(h.call(&key, "feedback", args).await).starts_with("feedback_changed"));
}
