// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reviewers' pages over one review store, driven through the hosted router.

use super::{
    loose_plan::{LoosePlan, PLAN},
    lost_write::LostWrites,
};
use crate::{
    fixtures::git,
    local_mode::file_store::only_record,
    nats_auth::fixture::{body, call, AuthFixture},
    nats_reviews::fixture::{device, Device},
    review_agent::ReviewAgent,
};
use axum::{body::to_bytes, http::Method, Router};
use futures_util::TryStreamExt;
use harnx_review::{
    access::AccessMode,
    auth::{config::OAuthProvider, Auth},
    listener::Bounds,
    model::ReviewTarget,
    plan_source::PlanUrl,
    reviews::{
        api::plan::plan_page_url,
        bucket::{files::FileStore, KvBucket},
        ReviewPolicy, ReviewStore, SubmissionReviews,
    },
    runtime, Service,
};
use serde_json::{json, Value};
use std::{future::Future, path::Path, sync::Arc, time::Duration};

pub const ALICE: u64 = 7;
pub const BOB: u64 = 8;

/// Where a desk keeps its reviews. Desks that share one see each other's writes.
#[derive(Clone)]
enum Shelf {
    Nats,
    Files(Arc<FileStore>),
}

impl Shelf {
    /// Changes the only review here behind the server's back.
    async fn rewrite(&self, js: &async_nats::jetstream::Context, change: impl FnOnce(&mut Value)) {
        let changed = |stored: &[u8]| {
            let mut record = serde_json::from_slice(stored).unwrap();
            change(&mut record);
            record.to_string().into()
        };
        match self {
            Self::Nats => {
                let reviews = js.get_key_value("harnx_review_documents").await.unwrap();
                let mut keys = reviews.keys().await.unwrap();
                let key = keys.try_next().await.unwrap().unwrap();
                let stored = reviews.get(&key).await.unwrap().unwrap();
                reviews.put(&key, changed(&stored)).await.unwrap();
            }
            Self::Files(files) => {
                let reviews = files.bucket("documents", 512 * 1024).unwrap();
                let (key, record, reviews) = only_record(reviews).await;
                let stored = changed(record.to_string().as_bytes());
                reviews.put(&key, stored).await.unwrap();
            }
        }
    }
}

/// The hosted review server with two signed-in reviewers.
pub struct Desk {
    pub plan: Arc<LoosePlan>,
    pub store: Arc<ReviewStore>,
    pub alice: Device,
    pub bob: Device,
    pub f: Arc<AuthFixture>,
    app: Router,
    service: Arc<Service>,
    auth: Arc<Auth>,
    shelf: Shelf,
}

/// Runs `scenario` on the NATS store and then on the file store, where new reviews take
/// submissions.
pub async fn on_both_shelves(scenario: impl AsyncFn(&Desk)) {
    let f = Arc::new(AuthFixture::new(OAuthProvider::OAuthApp).await);
    let dir = tempfile::tempdir().unwrap();
    let files = FileStore::open(dir.path(), ReviewPolicy::default().retention).unwrap();
    for (name, shelf) in [("nats", Shelf::Nats), ("files", Shelf::Files(files))] {
        println!("reviews in {name}");
        scenario(&Desk::open(&f, shelf, SubmissionReviews::All).await).await;
    }
}

impl Desk {
    /// A desk over a file store in `dir` that can lose the answer to a write.
    pub async fn losing_writes(dir: &Path) -> (Self, Arc<LostWrites>) {
        let f = Arc::new(AuthFixture::new(OAuthProvider::OAuthApp).await);
        let policy = ReviewPolicy {
            submission_reviews: SubmissionReviews::All,
            ..Default::default()
        };
        let files = FileStore::open(dir, policy.retention).unwrap();
        let bucket = |name| files.bucket(name, 512 * 1024).unwrap();
        let documents = Arc::new(LostWrites::new(bucket("documents")));
        let store = ReviewStore::with_buckets(documents.clone(), bucket("viewed"), policy);
        let store = store.unwrap();
        (Self::over(&f, Shelf::Files(files), store).await, documents)
    }

    async fn open(f: &Arc<AuthFixture>, shelf: Shelf, switch: SubmissionReviews) -> Self {
        let policy = ReviewPolicy {
            submission_reviews: switch,
            ..Default::default()
        };
        let store = match &shelf {
            Shelf::Nats => ReviewStore::open(&f.js, 1, policy).await,
            Shelf::Files(files) => ReviewStore::open_files(files, policy),
        };
        Self::over(f, shelf, store.unwrap()).await
    }

    async fn over(f: &Arc<AuthFixture>, shelf: Shelf, store: Arc<ReviewStore>) -> Self {
        let mut config = f.git.config("submissions");
        config.public_base = f.base.clone();
        config.limits.fetch_interval = Duration::ZERO;
        let service = Service::new(config, f.github().await).await.unwrap();
        let auth = f.auth().await;
        let plan = Arc::new(LoosePlan::default());
        let app = runtime::router(
            Arc::clone(&service),
            Arc::clone(&store),
            AccessMode::OAuth(Arc::clone(&auth)),
            runtime::PlanRoutes {
                source: plan.clone(),
                access: Default::default(),
            },
            &Bounds::default(),
        );
        Self {
            alice: device(f, &app, ALICE).await,
            bob: device(f, &app, BOB).await,
            f: Arc::clone(f),
            plan,
            store,
            app,
            service,
            auth,
            shelf,
        }
    }

    /// Another server over the same reviews, with the switch set to `switch`.
    pub async fn reopened(&self, switch: SubmissionReviews) -> Self {
        Self::open(&self.f, self.shelf.clone(), switch).await
    }

    /// Saves copies of the review's first comment until it has `count`. A request for each would
    /// take minutes.
    pub async fn copy_comment(&self, count: usize) {
        let copy = |record: &mut Value| {
            let comments = record["comments"].as_array_mut().unwrap();
            for n in comments.len()..count {
                let mut comment = comments[0].clone();
                comment["id"] = json!(format!("{n:032x}"));
                comments.push(comment);
            }
        };
        self.shelf.rewrite(&self.f.js, copy).await;
    }

    /// Fills up the text of the review's last comment until the record takes `bytes`.
    pub async fn pad_review(&self, bytes: usize) {
        let pad = |record: &mut Value| {
            let missing = bytes - record.to_string().len();
            let last = record["comments"].as_array_mut().unwrap().last_mut();
            let last = last.unwrap();
            let text = last["body"].as_str().unwrap().to_owned();
            last["body"] = json!(text + &"x".repeat(missing));
        };
        self.shelf.rewrite(&self.f.js, pad).await;
    }

    /// Makes the review's idempotency records look like those from before they kept what the
    /// request had added.
    pub async fn forget_what_keys_added(&self) {
        let forget = |record: &mut Value| {
            for kept in record["idempotency"].as_array_mut().unwrap() {
                kept.as_object_mut().unwrap().remove("created").unwrap();
            }
        };
        self.shelf.rewrite(&self.f.js, forget).await;
    }

    pub async fn sign_in(&self, user: u64) -> Device {
        device(&self.f, &self.app, user).await
    }

    /// An agent whose tools read and answer this desk's reviews.
    pub async fn agent(&self) -> ReviewAgent {
        ReviewAgent::start_over(
            &self.f.nats_url(),
            Arc::clone(&self.service),
            AccessMode::OAuth(Arc::clone(&self.auth)),
            Arc::clone(&self.store),
            self.plan.clone(),
        )
        .await
        .unwrap()
    }

    /// The review of the plan, linked now if it wasn't.
    pub async fn plan_review(&self) -> Subject {
        let target = ReviewTarget::Plan {
            plan_url: PLAN.into(),
        };
        let opened = self
            .store
            .open_plan_review(&target, "http://127.0.0.1:1/plans/x");
        let review = opened.await.unwrap().review;
        let base = "http://x/".parse().unwrap();
        let page = plan_page_url(&base, &PlanUrl::parse(PLAN).unwrap());
        Subject {
            target,
            api: page.replace("http://x/", "/review/api/"),
            token: Some(review.access_token.unwrap().expose().to_owned()),
            place: json!({
                "generation": review.generation, "item_url": PLAN, "revision": 1, "lines": null,
            }),
        }
    }

    /// The review of the head that `feature/name` has now, opened by `who` comparing it.
    pub async fn commit_review(&self, who: &Device) -> Subject {
        let compared = self.compare(who).await;
        let snapshot = &compared["snapshot"];
        let head_sha = snapshot["head_sha"].as_str().unwrap().to_owned();
        Subject {
            api: format!("/review/api/reviews/42/{head_sha}"),
            target: ReviewTarget::Commit {
                repo_id: 42,
                head_sha,
            },
            token: None,
            place: json!({
                "generation": compared["review"]["review"]["generation"],
                "locator": {"snapshot": snapshot, "file": compared["files"][0]},
                "lines": null,
            }),
        }
    }

    pub async fn compare(&self, who: &Device) -> Value {
        let path = "/review/api/compare?owner=owner&repo=repo&base=main&head=feature%2Fname";
        opened(call(&self.app, Method::GET, path, &who.read(), None).await).await
    }

    pub async fn open_snapshot(&self, who: &Device, snapshot: Value) -> Value {
        let (path, headers) = ("/review/api/reviews/open", who.write());
        opened(call(&self.app, Method::POST, path, &headers, Some(snapshot)).await).await
    }

    /// Pushes a commit to `feature/name`.
    pub async fn push_commit(&self) {
        let checkout = &self.f.git.checkout;
        let args = ["commit", "--allow-empty", "-m", "another head"];
        git(checkout, &args).await;
        self.f.git.push().await;
    }

    /// What `who` has open in a browser.
    pub fn tab<'a>(&self, who: &Device, subject: &'a Subject) -> Tab<'a> {
        Tab {
            app: self.app.clone(),
            store: Arc::clone(&self.store),
            who: who.clone(),
            subject,
        }
    }
}

async fn opened(response: axum::response::Response) -> Value {
    let status = response.status();
    let opened = body(response).await;
    assert_eq!(status, 200, "{opened}");
    opened
}

/// A review and where its page sends requests.
pub struct Subject {
    pub target: ReviewTarget,
    pub api: String,
    token: Option<String>,
    /// A new comment's request without its text.
    pub place: Value,
}

pub struct Tab<'a> {
    app: Router,
    store: Arc<ReviewStore>,
    who: Device,
    pub subject: &'a Subject,
}

pub type Answer = (u16, Value);

impl Tab<'_> {
    /// Sends `data`, with the review's generation added, to `suffix` under the review's path.
    pub fn sending(
        &self,
        method: Method,
        (suffix, key): (&str, Option<&str>),
        mut data: Value,
    ) -> impl Future<Output = Answer> + Send + 'static {
        data["generation"] = self.subject.place["generation"].clone();
        let mut headers = self.who.write();
        if let Some(token) = &self.subject.token {
            headers.insert("x-review-token", token.parse().unwrap());
        }
        if let Some(key) = key {
            headers.insert("idempotency-key", key.parse().unwrap());
        }
        let data = (method != Method::GET).then_some(data);
        let (app, path) = (self.app.clone(), format!("{}{suffix}", self.subject.api));
        async move {
            let response = call(&app, method, &path, &headers, data).await;
            let status = response.status().as_u16();
            let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            // axum's own refusals are plain text.
            let text = || json!(String::from_utf8_lossy(&bytes));
            (
                status,
                serde_json::from_slice(&bytes).unwrap_or_else(|_| text()),
            )
        }
    }

    async fn done(&self, method: Method, suffix: &str, data: Value) -> Value {
        let (status, answer) = self.sending(method, (suffix, None), data).await;
        assert_eq!(status, 200, "{suffix}: {answer}");
        answer
    }

    /// The whole response to loading the review.
    pub async fn load(&self) -> Value {
        self.done(Method::GET, "", json!({})).await
    }

    /// The stored review as browsers get it.
    pub async fn review(&self) -> Value {
        let loaded = self.load().await;
        let version = loaded["review"].get("review");
        version.unwrap_or(&loaded["review"]).clone()
    }

    pub async fn thread(&self, id: &str) -> Value {
        thread(&self.review().await, id)
    }

    pub fn comment_request(&self, text: &str) -> Value {
        let mut request = self.subject.place.clone();
        request["body"] = json!(text);
        request
    }

    /// Returns the new comment's id.
    pub async fn comment(&self, text: &str) -> String {
        let request = self.comment_request(text);
        let saved = self.done(Method::POST, "/comments", request).await;
        saved["comment_id"].as_str().unwrap().to_owned()
    }

    pub async fn reply_request(&self, id: &str, text: &str) -> Value {
        json!({"version": self.thread(id).await["version"], "body": text})
    }

    /// Returns the new reply's id.
    pub async fn reply(&self, id: &str, text: &str) -> String {
        let request = self.reply_request(id, text).await;
        let path = format!("/comments/{id}/replies");
        let saved = self.done(Method::POST, &path, request).await;
        saved["reply_id"].as_str().unwrap().to_owned()
    }

    pub async fn edit(&self, id: &str, text: &str) -> Value {
        let content_version = self.thread(id).await["content_version"].clone();
        let request = json!({"content_version": content_version, "body": text});
        let path = format!("/comments/{id}");
        self.done(Method::PATCH, &path, request).await
    }

    pub async fn delete(&self, id: &str) -> Value {
        let content_version = self.thread(id).await["content_version"].clone();
        let request = json!({"content_version": content_version});
        let path = format!("/comments/{id}");
        self.done(Method::DELETE, &path, request).await
    }

    pub async fn complete(&self, id: &str, completed: bool) -> Value {
        let version = self.thread(id).await["version"].clone();
        let request = json!({"version": version, "completed": completed});
        let path = format!("/comments/{id}/completed");
        self.done(Method::PUT, &path, request).await
    }

    /// A submit of everything the page shows its reviewer as unsent.
    pub async fn submit_request(&self, verdict: &str, message: &str) -> Value {
        let loaded = self.load().await;
        submit_of_all_unsent(&loaded, self.who.user, (verdict, message))
    }

    /// The record's revision and everything in it.
    pub async fn stored(&self) -> Value {
        let version = self
            .store
            .read(&self.subject.target)
            .await
            .unwrap()
            .unwrap();
        json!([version.revision, version.review])
    }

    pub fn submitting(
        &self,
        key: &str,
        request: &Value,
    ) -> impl Future<Output = Answer> + Send + 'static {
        let path = ("/submissions", Some(key));
        self.sending(Method::POST, path, request.clone())
    }

    /// Submits everything unsent, which must succeed.
    pub async fn submit(&self, key: &str, verdict: &str, message: &str) -> Value {
        let request = self.submit_request(verdict, message).await;
        let (status, answer) = self.submitting(key, &request).await;
        assert_eq!(status, 200, "{answer}");
        answer
    }

    /// Sends a submit that must be refused with `refusal`, and checks that it wrote nothing.
    /// Returns the message.
    pub async fn refused(&self, key: &str, request: &Value, refusal: (u16, &str)) -> String {
        let before = self.stored().await;
        let (status, answer) = self.submitting(key, request).await;
        assert_eq!(
            (status, answer["error"].as_str().unwrap()),
            refusal,
            "{answer}"
        );
        assert_eq!(self.stored().await, before);
        answer["message"].as_str().unwrap().to_owned()
    }
}

/// The submit request for everything that a response to loading a review shows `user` as unsent,
/// without the generation.
pub fn submit_of_all_unsent(loaded: &Value, user: u64, (verdict, message): (&str, &str)) -> Value {
    let review = loaded["review"].get("review").unwrap_or(&loaded["review"]);
    let mine = |entry: &&Value| entry["author"]["github_user_id"] == user;
    let mut submissions = review["submissions"].as_array().unwrap().iter();
    let last = submissions.rfind(mine);
    let comments = review["comments"].as_array().unwrap().iter();
    let threads = comments.filter_map(|comment| {
        let unsent = comment["unsent"].as_array().unwrap().iter().find(mine)?;
        Some(json!({
            "id": comment["id"], "own": mine(&comment),
            "content_version": unsent["content_version"], "replies": unsent["replies"],
            "reopened": unsent["reopened"],
        }))
    });
    let threads: Vec<_> = threads.collect();
    json!({
        "verdict": verdict, "message": message,
        "expected": {
            "last_submission": last.map(|last| &last["number"]),
            "plan_version": loaded["plan_version"], "threads": threads,
        },
    })
}

pub fn thread(review: &Value, id: &str) -> Value {
    let mut comments = review["comments"].as_array().unwrap().iter();
    comments
        .find(|comment| comment["id"] == id)
        .unwrap()
        .clone()
}

/// The ids of the reviewers with something unsent in a thread.
pub fn waiting(thread: &Value) -> Vec<u64> {
    let unsent = thread["unsent"].as_array().unwrap().iter();
    unsent
        .map(|changes| changes["author"]["github_user_id"].as_u64().unwrap())
        .collect()
}

/// The outcome of a submit, whether it was a replay, and the number of the submission returned.
pub fn outcome(answer: &Value) -> (&str, bool, u64) {
    (
        answer["outcome"].as_str().unwrap(),
        answer["replayed"].as_bool().unwrap(),
        answer["submission"]["number"].as_u64().unwrap(),
    )
}
