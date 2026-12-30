// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::nats_auth::fixture::{body, call, headers, mutation_headers, AuthFixture};
use crate::review_agent::ReviewAgent;
use axum::{
    http::{HeaderMap, Method, StatusCode},
    Router,
};
use harnx_review::{
    access::AccessMode,
    auth::{config::OAuthProvider, Auth},
    listener::Bounds,
    reviews::{ReviewPolicy, ReviewStore},
    runtime, Service,
};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};

pub struct ReviewFixture {
    pub auth: AuthFixture,
    pub a: Replica,
    pub b: Replica,
    pub alice: Device,
    pub alice_b: Device,
    pub bob: Device,
    pub client: reqwest::Client,
    policy: ReviewPolicy,
    agent: tokio::sync::OnceCell<ReviewAgent>,
}
pub struct Replica {
    pub app: Router,
    pub url: String,
    pub store: Arc<ReviewStore>,
    pub service: Arc<Service>,
    /// The replica's real gate, for tests that wrap it in another `AccessControl`.
    pub auth: Arc<Auth>,
    pub js: async_nats::jetstream::Context,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Replica {
    fn drop(&mut self) {
        self.store.events.stop();
        self.server.abort();
    }
}
#[derive(Clone)]
pub struct Device {
    pub user: u64,
    pub cookie: String,
    pub csrf: String,
}
impl Device {
    pub fn read(&self) -> HeaderMap {
        headers(&self.cookie)
    }
    pub fn write(&self) -> HeaderMap {
        mutation_headers(&self.cookie, &self.csrf)
    }
}
impl ReviewFixture {
    pub async fn new() -> Self {
        Self::policy(ReviewPolicy::default()).await
    }
    pub async fn policy(policy: ReviewPolicy) -> Self {
        Self::policies(policy, Default::default()).await
    }
    pub async fn policies(
        policy: ReviewPolicy,
        auth_policy: harnx_review::auth::config::AuthPolicy,
    ) -> Self {
        let auth = AuthFixture::new(OAuthProvider::OAuthApp).await;
        let a = replica(
            &auth,
            "reviews-a",
            policy.clone(),
            auth_policy.clone(),
            false,
            |_| (),
        )
        .await;
        let b = replica(
            &auth,
            "reviews-b",
            policy.clone(),
            auth_policy,
            false,
            |_| (),
        )
        .await;
        let alice = device(&auth, &a.app, 7).await;
        let alice_b = device(&auth, &b.app, 7).await;
        let bob = device(&auth, &b.app, 8).await;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(60))
            .build()
            .unwrap();
        Self {
            auth,
            a,
            b,
            alice,
            alice_b,
            bob,
            client,
            policy,
            agent: Default::default(),
        }
    }
    pub fn path(&self) -> String {
        format!("/review/api/reviews/42/{}", self.auth.git.feature)
    }
    pub async fn request(
        &self,
        replica: &Replica,
        method: Method,
        path: &str,
        headers: HeaderMap,
        data: Option<Value>,
    ) -> reqwest::Response {
        let mut request = self
            .client
            .request(method, format!("{}{path}", replica.url))
            .headers(headers);
        if let Some(data) = data {
            request = request.json(&data);
        }
        request.send().await.unwrap()
    }
    pub async fn json(
        &self,
        replica: &Replica,
        method: Method,
        path: &str,
        headers: HeaderMap,
        data: Option<Value>,
    ) -> Value {
        let response = self.request(replica, method, path, headers, data).await;
        let status = response.status();
        let value: Value = response.json().await.unwrap();
        assert!(status.is_success(), "{status}: {value}");
        value
    }
    pub async fn compare(&self, replica: &Replica, device: &Device) -> Value {
        self.json(
            replica,
            Method::GET,
            "/review/api/compare?owner=owner&repo=repo&base=main&head=feature%2Fname",
            device.read(),
            None,
        )
        .await
    }
    pub async fn read(&self, replica: &Replica, device: &Device) -> Value {
        self.json(replica, Method::GET, &self.path(), device.read(), None)
            .await
    }
    /// The linked agent session, reading GitHub through replica B's service.
    pub async fn agent(&self) -> &ReviewAgent {
        self.agent
            .get_or_init(|| async {
                ReviewAgent::start(
                    &self.auth.nats_url(),
                    Arc::clone(&self.b.service),
                    AccessMode::OAuth(self.b.auth.clone()),
                    self.policy.clone(),
                )
                .await
                .unwrap()
            })
            .await
    }
    /// An agent session that reads GitHub through `replica`'s service.
    pub async fn agent_on(&self, replica: &Replica) -> ReviewAgent {
        ReviewAgent::start(
            &self.auth.nats_url(),
            Arc::clone(&replica.service),
            AccessMode::OAuth(replica.auth.clone()),
            self.policy.clone(),
        )
        .await
        .unwrap()
    }
    /// The agent's `reviews_feedback` for the feature head.
    pub async fn feedback(&self) -> Value {
        self.feedback_at(&self.auth.git.feature).await
    }
    pub async fn feedback_at(&self, head_sha: &str) -> Value {
        self.agent()
            .await
            .feedback(42, head_sha, json!({}))
            .await
            .unwrap()
    }
    /// Calls an agent thread tool (`reply`, `resolve`, `feedback`) on the feature head.
    pub async fn agent_call(&self, tool: &str, args: Value) -> Result<Value, String> {
        self.agent()
            .await
            .call(42, &self.auth.git.feature, tool, args)
            .await
    }
    pub async fn comment(
        &self,
        replica: &Replica,
        device: &Device,
        comparison: &Value,
        text: &str,
    ) -> Value {
        let file = comparison["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["new_path"] == "a.txt")
            .unwrap_or(&comparison["files"][0]);
        let created = self.json(replica, Method::POST, &self.endpoint("/comments"), device.write(), Some(json!({"generation":comparison["review"]["review"]["generation"], "body":text, "locator":{"snapshot":comparison["snapshot"],"file":file}, "lines":null}))).await;
        version_only(created)
    }
    pub async fn submit(
        &self,
        replica: &Replica,
        device: &Device,
        version: &Value,
        selected: Value,
    ) -> Value {
        self.json(
            replica,
            Method::POST,
            &self.endpoint("/submit"),
            device.write(),
            Some(submit_body(version, selected)),
        )
        .await
    }
}
/// The `ReviewVersion` of a response that says more than that.
pub fn version_only(response: Value) -> Value {
    json!({"revision": response["revision"], "review": response["review"]})
}
pub fn submit_body(version: &Value, selected: Value) -> Value {
    json!({"generation":version["review"]["generation"], "expected_revision":version["revision"], "selected":selected})
}
pub fn selection(comments: &[Value]) -> Value {
    Value::Array(
        comments
            .iter()
            .map(|c| json!({"id":c["id"],"content_version":c["content_version"]}))
            .collect(),
    )
}
pub async fn device(f: &AuthFixture, app: &Router, user: u64) -> Device {
    let cookie = f.login(app, user).await;
    let response = call(
        app,
        Method::GET,
        "/review/api/auth/session",
        &headers(&cookie),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    Device {
        user,
        cookie,
        csrf: body(response).await["csrf_token"].as_str().unwrap().into(),
    }
}
// qual:allow(srp, max_parameters=6) reason: "the one constructor every replica variant goes through; its callers pass each setting explicitly"
async fn replica(
    f: &AuthFixture,
    name: &str,
    policy: ReviewPolicy,
    auth_policy: harnx_review::auth::config::AuthPolicy,
    local: bool,
    limits: impl FnOnce(&mut harnx_review::config::Limits),
) -> Replica {
    let auth_config = f.config();
    let js = async_nats::jetstream::new(async_nats::connect(f.nats_url()).await.unwrap());
    let auth = Auth::open(
        auth_config,
        &js,
        f.github().await,
        f.base.clone(),
        harnx_review::auth::AuthOptions {
            policy: auth_policy,
            endpoints: harnx_review::auth::config::OAuthEndpoints::loopback_fixture(
                f.origin.clone(),
            )
            .unwrap(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let store = ReviewStore::open(&js, 1, policy).await.unwrap();
    let mut config = f.git.config(name);
    config.public_base = f.base.clone();
    config.limits.cache_idle_ttl = Duration::from_millis(1);
    limits(&mut config.limits);
    if local {
        config.source_mode = harnx_review::config::SourceMode::ConfiguredLocal;
        config.local_repos = vec![harnx_review::config::LocalRepo {
            repo: harnx_review::model::RepoName::new("owner", "repo").unwrap(),
            expected_id: 42,
            path: f.git.checkout.clone(),
        }];
    }
    let service = Service::new(config, f.github().await).await.unwrap();
    let app = runtime::router(
        service.clone(),
        store.clone(),
        AccessMode::OAuth(Arc::clone(&auth)),
        runtime::PlanRoutes {
            source: Arc::new(harnx_review::plan_source::NatsPlanSource::new(js.clone())),
            access: Default::default(),
        },
        &Bounds::default(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let serving = app.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, serving).await.unwrap();
    });
    Replica {
        app,
        url,
        store,
        service,
        auth,
        js,
        server,
    }
}

impl ReviewFixture {
    pub fn endpoint(&self, suffix: &str) -> String {
        format!("{}{suffix}", self.path())
    }
    pub fn comment_path(&self, id: &str) -> String {
        self.endpoint(&format!("/comments/{id}"))
    }
    pub fn reply_path(&self, id: &str) -> String {
        self.endpoint(&format!("/comments/{id}/replies"))
    }
    pub fn events_path(&self, generation: &str) -> String {
        self.endpoint(&format!("/events?generation={generation}"))
    }
    pub async fn two_comments(&self) -> (Value, Value) {
        let comparison = self.compare(&self.a, &self.alice).await;
        self.comment(&self.a, &self.alice, &comparison, "one").await;
        let saved = self
            .comment(&self.b, &self.alice_b, &comparison, "two")
            .await;
        (comparison, saved)
    }
    pub async fn stream(
        &self,
        replica: &Replica,
        device: &Device,
        comparison: &Value,
    ) -> reqwest::Response {
        let generation = comparison["review"]["review"]["generation"]
            .as_str()
            .unwrap();
        let response = self
            .request(
                replica,
                Method::GET,
                &self.events_path(generation),
                device.read(),
                None,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        response
    }
}

impl ReviewFixture {
    pub async fn watching(policy: ReviewPolicy) -> (Self, Value, reqwest::Response) {
        let fixture = Self::policy(policy).await;
        let comparison = fixture.compare(&fixture.a, &fixture.alice).await;
        let response = fixture
            .stream(&fixture.b, &fixture.alice_b, &comparison)
            .await;
        (fixture, comparison, response)
    }
}

impl ReviewFixture {
    pub async fn open_events(&self) -> (String, reqwest::Response) {
        let comparison = self.compare(&self.a, &self.alice).await;
        let generation = comparison["review"]["review"]["generation"]
            .as_str()
            .unwrap();
        let path = self.events_path(generation);
        let response = self.stream(&self.b, &self.alice_b, &comparison).await;
        (path, response)
    }
}

pub fn viewed_file(comparison: &Value) -> Value {
    let file = comparison["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["new_path"] == "edit.txt")
        .unwrap();
    json!({"base_sha":comparison["snapshot"]["base_sha"],"merge_base_sha":comparison["snapshot"]["merge_base_sha"],"path":file["new_path"],"old_id":file["old_id"],"new_id":file["new_id"],"viewed":true,"collapsed":true})
}

impl ReviewFixture {
    pub async fn opened(&self) -> (Value, String) {
        let comparison = self.compare(&self.a, &self.alice).await;
        let generation = comparison["review"]["review"]["generation"]
            .as_str()
            .unwrap()
            .to_owned();
        (comparison, generation)
    }
    pub async fn competing_submissions(&self) -> (Value, Value, Value) {
        let (_, saved) = self.two_comments().await;
        let comments = saved["review"]["comments"].as_array().unwrap();
        let first = submit_body(&saved, selection(&comments[..1]));
        let second = submit_body(&saved, selection(&comments[1..]));
        (saved, first, second)
    }
}

pub fn assert_comments_equal(left: &Value, right: &Value) {
    // Submit selections are normalized by id; browser storage order reflects successful saves.
    let mut left = left.as_array().unwrap().clone();
    let mut right = right.as_array().unwrap().clone();
    left.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    right.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    assert_eq!(left, right);
}

impl ReviewFixture {
    pub async fn local_replica(&self) -> Replica {
        replica(
            &self.auth,
            "reviews-local",
            Default::default(),
            Default::default(),
            true,
            |_| (),
        )
        .await
    }

    /// Another GitHub-backed replica with its own cache root and adjusted limits, and a
    /// signed-in device for `user` on it.
    pub async fn replica_with(
        &self,
        name: &str,
        user: u64,
        limits: impl FnOnce(&mut harnx_review::config::Limits),
    ) -> (Replica, Device) {
        let replica = replica(
            &self.auth,
            name,
            Default::default(),
            Default::default(),
            false,
            limits,
        )
        .await;
        let device = device(&self.auth, &replica.app, user).await;
        (replica, device)
    }
}

impl ReviewFixture {
    pub async fn saved_comment(&self, text: &str) -> (Value, Value, String) {
        let (comparison, generation) = self.opened().await;
        let saved = self.comment(&self.a, &self.alice, &comparison, text).await;
        (comparison, saved, generation)
    }

    pub async fn submitted_comment(&self, text: &str) -> (Value, Value, String) {
        let (comparison, saved, generation) = self.saved_comment(text).await;
        let selected = selection(saved["review"]["comments"].as_array().unwrap());
        self.submit(&self.a, &self.alice, &saved, selected).await;
        (comparison, saved, generation)
    }

    /// Saves one comment and returns the review, the new thread's id and the generation.
    pub async fn saved_thread(&self, text: &str) -> (Value, String, String) {
        let (_, saved, generation) = self.saved_comment(text).await;
        let id = saved["review"]["comments"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        (saved, id, generation)
    }
}

impl ReviewFixture {
    /// The documents bucket and the key of the fixture's review document.
    pub async fn review_document(&self) -> (async_nats::jetstream::kv::Store, String) {
        use futures_util::TryStreamExt;
        let kv = self
            .auth
            .js
            .get_key_value("harnx_review_documents")
            .await
            .unwrap();
        let keys: Vec<String> = kv.keys().await.unwrap().try_collect().await.unwrap();
        let key = keys
            .into_iter()
            .find(|key| key.starts_with("r.42."))
            .unwrap();
        (kv, key)
    }

    pub async fn replace_published_history(&self) {
        use crate::fixtures::git;
        git(
            &self.auth.git.checkout,
            &["reset", "--hard", &self.auth.git.base],
        )
        .await;
        tokio::fs::write(
            self.auth.git.checkout.join("edit.txt"),
            "replacement bytes\n",
        )
        .await
        .unwrap();
        git(&self.auth.git.checkout, &["add", "."]).await;
        git(
            &self.auth.git.checkout,
            &["commit", "-m", "replace published history"],
        )
        .await;
        self.auth.git.push().await;
        git(
            &self.auth.git.remote,
            &["reflog", "expire", "--expire=now", "--all"],
        )
        .await;
        git(&self.auth.git.remote, &["gc", "--prune=now"]).await;
    }
}
