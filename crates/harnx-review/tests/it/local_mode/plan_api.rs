// SPDX-License-Identifier: MIT OR Apache-2.0

//! Plan review HTTP routes in local mode: linked plans only, server-side anchor checks, direct
//! HTML attachment delivery, sandboxed image previews, and framing policy.

use super::{instances, review_path, token_file, Local, COMPARE};
use crate::nats_auth::fixture::{body, call, headers, AuthFixture};
use axum::{
    body::to_bytes,
    http::{header, Method, StatusCode},
};
use harnx_blob_store::plans::{self, PlanDocument, PlanFrontMatter, TaskDocument, TaskFrontMatter};
use harnx_core::cid_url::{CidUrl, PlanItem, SessionRef};
use harnx_review::{
    auth::config::OAuthProvider,
    model::ReviewTarget,
    plan_source::PlanUrl,
    reviews::{
        api::plan::plan_page_url,
        registrations::{Registration, Registrations, Route},
        ReviewPolicy, ReviewStore,
    },
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::Duration};

mod attachments;
mod hosted;
mod refusals;

const HTML: &[u8] =
    b"<!doctype html><title>Mockup</title><p>Plan mockup</p><script>window.__ok=1;</script>\n";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
const SVG: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>";
const TASK_BODY: &str = "Line one.\nLine two.\nLine three.\n";

pub(super) struct Seeded {
    pub(super) plan: PlanUrl,
    pub(super) target: ReviewTarget,
    pub(super) task: CidUrl,
    pub(super) html: CidUrl,
    pub(super) png: CidUrl,
    pub(super) big: CidUrl,
    pub(super) svg: CidUrl,
    pub(super) unlinked: CidUrl,
    /// Linked from the task but never stored.
    pub(super) missing: CidUrl,
    pub(super) kv: async_nats::jetstream::kv::Store,
}

fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(super) fn plan_cid(session: &SessionRef, slug: &str, item: PlanItem) -> CidUrl {
    CidUrl::Plan {
        session: session.clone(),
        slug: slug.into(),
        item,
    }
}

pub(super) fn session() -> SessionRef {
    SessionRef::new(Some("pantheon/daedalus".into()), "abcDEF".into()).unwrap()
}

fn target(plan: &PlanUrl) -> ReviewTarget {
    ReviewTarget::Plan {
        plan_url: plan.to_string(),
    }
}

/// `/plans/<encodeURIComponent(plan)>` relative to the server root.
fn encoded(plan: &PlanUrl) -> String {
    let base: url::Url = "http://x/".parse().unwrap();
    plan_page_url(&base, plan)
        .rsplit('/')
        .next()
        .unwrap()
        .to_owned()
}

pub(super) fn api(plan: &PlanUrl, suffix: &str) -> String {
    format!("/api/plans/{}{suffix}", encoded(plan))
}

/// The attachment listener path for `media` (spelled exactly as given) under `credential`.
fn attachment_path(plan: &PlanUrl, credential: &str, media: &str) -> String {
    let media = media.strip_prefix("cid:media:").unwrap();
    format!("/plans/{}/{credential}/media/{media}", encoded(plan))
}

/// The credential segment of an attachment `href`.
fn credential_of(href: &str) -> String {
    let url = url::Url::parse(href).unwrap();
    url.path_segments().unwrap().nth(2).unwrap().to_owned()
}

/// The path of the view's `href` for `media`.
pub(super) fn href_path(view: &Value, media: &CidUrl) -> String {
    let href = attachment(view, media)["href"].as_str().unwrap();
    url::Url::parse(href).unwrap().path().to_owned()
}

/// A plan whose task links an HTML mockup, an attachment over the preview bound and an SVG.
/// Another stored attachment is not linked from anywhere, and one linked attachment was never
/// stored.
pub(super) async fn seed(js: &async_nats::jetstream::Context) -> Seeded {
    let session = session();
    let index = plan_cid(&session, "review-me", PlanItem::Index);
    let task = plan_cid(&session, "review-me", PlanItem::Task("t1".into()));
    let kv = harnx_blob_store::ensure_plans_bucket(js, 1).await.unwrap();
    let attachments = harnx_blob_store::create_or_open_attachments_bucket(js, 1)
        .await
        .unwrap();
    let big_bytes = vec![b'x'; 8 * 1024 * 1024 + 1];
    let media = |bytes: &[u8]| harnx_blob_store::media_cid_url(&session, &hash(bytes));
    let (html, png, big, svg) = (media(HTML), media(PNG), media(&big_bytes), media(SVG));
    let unlinked = media(b"not linked");
    let missing = media(b"never stored");
    for (url, bytes, mime) in [
        (&html, HTML, "text/html"),
        (&png, PNG, "image/png"),
        (&big, &big_bytes[..], "text/html"),
        (&svg, SVG, "image/svg+xml"),
        (&unlinked, b"not linked".as_slice(), "text/html"),
    ] {
        harnx_blob_store::put_media(&attachments, url, bytes, mime)
            .await
            .unwrap();
    }
    let index_content = plans::serialize_plan(&PlanDocument {
        front: PlanFrontMatter {
            id: "review-me".into(),
            title: Some("Review me".into()),
            created_at: "2026-01-01T00:00:00Z".into(),
            ..Default::default()
        },
        body: "# Review me\n\nGoals.\n".into(),
    })
    .unwrap();
    plans::create_document(&kv, &index, &index_content)
        .await
        .unwrap();
    let task_content = plans::serialize_task(&TaskDocument {
        front: TaskFrontMatter {
            id: "t1".into(),
            title: "Build the thing".into(),
            summary: None,
            author: None,
            assignee: None,
            executor: None,
            tags: vec![],
            plan: index.to_string(),
            status: "open".into(),
            created_at: "2026-01-02T00:00:00Z".into(),
            updated_at: None,
            dependencies: vec![],
        },
        body: format!(
            "{TASK_BODY}\nMockup {html}, image {png}, big {big}, vector {svg}, lost {missing}.\n"
        ),
    })
    .unwrap();
    plans::create_document(&kv, &task, &task_content)
        .await
        .unwrap();
    let plan = PlanUrl::parse(&index.to_string()).unwrap();
    Seeded {
        target: target(&plan),
        plan,
        task,
        html,
        png,
        big,
        svg,
        unlinked,
        missing,
        kv,
    }
}

/// Links the plan the way `reviews_link_plan` will: a review document at the page URL.
pub(super) async fn link(local: &Local, plan: &PlanUrl) -> Value {
    let url = plan_page_url(&local.base().parse().unwrap(), plan);
    let review = local
        .runtime
        .store
        .open_plan_review(&target(plan), &url)
        .await
        .unwrap();
    let token = review.review.access_token.as_ref().unwrap().expose();
    *local.plan_token.lock().unwrap() = Some(token.to_owned());
    serde_json::to_value(review).unwrap()
}

pub(super) fn item<'a>(view: &'a Value, url: &CidUrl) -> &'a Value {
    view["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["url"] == url.to_string())
        .unwrap()
}

pub(super) fn attachment<'a>(view: &'a Value, url: &CidUrl) -> &'a Value {
    view["attachments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["url"] == url.to_string())
        .unwrap()
}

fn plan_url(slug: &str) -> PlanUrl {
    PlanUrl::parse(&plan_cid(&session(), slug, PlanItem::Index).to_string()).unwrap()
}

fn page(plan: &PlanUrl) -> String {
    format!("/plans/{}", encoded(plan))
}

pub(super) fn comment(
    generation: &Value,
    item_url: &CidUrl,
    revision: Option<u64>,
    lines: Value,
) -> Value {
    json!({
        "generation": generation,
        "body": "Please clarify.",
        "item_url": item_url.to_string(),
        "revision": revision,
        "lines": lines,
    })
}

pub(super) fn lines(start: u32, end: u32) -> Value {
    json!({"start": start, "end": end})
}

pub(super) fn comments(review: &Value) -> &Vec<Value> {
    review["review"]["comments"].as_array().unwrap()
}

/// A local server with the seeded plan stored but not linked yet.
struct Fixture {
    local: Local,
    s: Seeded,
    _f: AuthFixture,
}

impl Fixture {
    async fn start() -> Self {
        let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
        let local = Local::start(&f, instances(&f), token_file(&f)).await;
        local.ready().await;
        let s = seed(&f.js).await;
        Self { local, s, _f: f }
    }

    async fn linked() -> Self {
        let fx = Self::start().await;
        link(&fx.local, &fx.s.plan).await;
        fx
    }

    async fn read(&self, path: &str) -> axum::response::Response {
        call(
            &self.local.app,
            Method::GET,
            path,
            &self.local.read_headers(),
            None,
        )
        .await
    }

    /// `method` on the attachment listener, with the `Host` it answers to.
    async fn fetch_as(&self, method: Method, path: &str) -> axum::response::Response {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(header::HOST, self.attachment_host().parse().unwrap());
        call(&self.local.attachments, method, path, &headers, None).await
    }

    async fn fetch(&self, path: &str) -> axum::response::Response {
        self.fetch_as(Method::GET, path).await
    }

    fn attachment_host(&self) -> String {
        let serving = self.local.runtime.attachments.as_ref().unwrap();
        serving.addr.to_string()
    }

    async fn view(&self) -> Value {
        let (status, view) = self.local.get(&api(&self.s.plan, "")).await;
        assert_eq!(status, StatusCode::OK, "{view}");
        view
    }

    async fn create(&self, request: Value) -> (StatusCode, Value) {
        let path = api(&self.s.plan, "/comments");
        let headers = self.local.write_headers();
        self.local
            .send(Method::POST, &path, &headers, request)
            .await
    }

    /// Creates a comment that must succeed and returns the review.
    async fn created(&self, request: Value) -> Value {
        let (status, review) = self.create(request).await;
        assert_eq!(status, StatusCode::OK, "{review}");
        review
    }

    /// Creates a whole-item comment on the seeded task. Returns the generation, the task's
    /// revision and the new comment's id.
    async fn task_comment(&self) -> (Value, u64, String) {
        let (generation, revision) = draft_basis(&self.view().await, &self.s.task);
        let review = self
            .created(comment(
                &generation,
                &self.s.task,
                Some(revision),
                Value::Null,
            ))
            .await;
        let id = review["comment_id"].as_str().unwrap().to_owned();
        (generation, revision, id)
    }

    async fn write(&self, method: Method, suffix: &str, request: Value) -> Value {
        let path = api(&self.s.plan, suffix);
        let headers = self.local.write_headers();
        let (status, review) = self.local.send(method, &path, &headers, request).await;
        assert_eq!(status, StatusCode::OK, "{review}");
        review
    }
}

/// The view's review generation and the seeded task's revision.
pub(super) fn draft_basis(view: &Value, task: &CidUrl) -> (Value, u64) {
    let generation = view["review"]["review"]["generation"].clone();
    (generation, item(view, task)["revision"].as_u64().unwrap())
}

#[tokio::test]
async fn plan_routes_need_a_link_and_an_existing_plan() {
    let fx = Fixture::start().await;
    let (local, s) = (&fx.local, &fx.s);

    // Not linked yet: nothing is served, not even the attachment.
    let (status, error) = local.get(&api(&s.plan, "")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["error"], "not_found");
    let response = fx
        .fetch(&attachment_path(&s.plan, "cred", &s.html.to_string()))
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    // Linked but the plan doesn't exist.
    let ghost = plan_url("ghost");
    link(local, &ghost).await;
    let (status, error) = local.get(&api(&ghost, "")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["error"], "plan_not_found");
}

#[tokio::test]
async fn a_task_status_change_keeps_the_plan_version() {
    let fx = Fixture::linked().await;
    let before = fx.view().await;
    let version = before["plan_version"].as_str().unwrap();
    assert!(version.starts_with("v1-nats-"), "{version}");

    plans::update_document(&fx.s.kv, &fx.s.task, |current| {
        let mut task = plans::parse_task(current)?;
        task.front.status = "closed".into();
        plans::serialize_task(&task)
    })
    .await
    .unwrap();

    let after = fx.view().await;
    let task = &fx.s.task;
    assert_ne!(
        item(&after, task)["revision"],
        item(&before, task)["revision"]
    );
    assert_eq!(after["plan_version"], before["plan_version"]);
}

#[tokio::test]
async fn a_task_body_edit_changes_the_plan_version() {
    let fx = Fixture::linked().await;
    let before = fx.view().await;

    plans::update_document(&fx.s.kv, &fx.s.task, |current| {
        Ok(current.replace("Line two.", "Line 2."))
    })
    .await
    .unwrap();

    let after = fx.view().await;
    assert_ne!(after["plan_version"], before["plan_version"]);
}

#[tokio::test]
async fn plan_view_lists_items_and_attachment_eligibility() {
    let fx = Fixture::linked().await;
    let s = &fx.s;
    let response = fx.read(&api(&s.plan, "")).await;
    assert_eq!(response.headers()[header::X_FRAME_OPTIONS], "DENY");
    assert_eq!(response.status(), StatusCode::OK);
    let view = body(response).await;
    assert_eq!(view["plan_url"], s.plan.to_string());
    assert_eq!(
        view["page_url"],
        plan_page_url(&fx.local.base().parse().unwrap(), &s.plan)
    );
    let task = item(&view, &s.task);
    assert_eq!(task["kind"], "task");
    assert!(task["content"].as_str().unwrap().contains("Line two.\n"));
    assert_eq!(view["attachments"].as_array().unwrap().len(), 5);
    let html = attachment(&view, &s.html);
    assert_eq!(
        (&html["preview"], &html["eligible"], html.get("reason")),
        (&json!("html"), &json!(true), None)
    );
    let png = attachment(&view, &s.png);
    assert_eq!(
        (&png["preview"], &png["eligible"], png.get("reason")),
        (&json!("image"), &json!(true), None)
    );
    let big = attachment(&view, &s.big);
    assert_eq!(
        (&big["eligible"], &big["reason"]),
        (&json!(false), &json!("too_large"))
    );
    let svg = attachment(&view, &s.svg);
    assert_eq!(
        (&svg["preview"], &svg["reason"]),
        (&json!("none"), &json!("no_preview"))
    );
    let missing = attachment(&view, &s.missing);
    assert_eq!(
        (&missing["eligible"], &missing["reason"]),
        (&json!(false), &json!("missing"))
    );
}

#[tokio::test]
async fn plan_api_needs_the_token_and_the_current_generation() {
    let fx = Fixture::linked().await;
    let s = &fx.s;
    let path = api(&s.plan, "");
    let token = fx.local.plan_token.lock().unwrap().clone().unwrap();
    let (_, unlinked) = fx.local.get(&api(&plan_url("not-linked"), "")).await;
    for presented in [None, Some("wrong".to_owned()), Some(format!("{token}x"))] {
        *fx.local.plan_token.lock().unwrap() = presented.clone();
        let (status, error) = fx.local.get(&path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{presented:?}");
        assert_eq!(error, unlinked, "{presented:?}");
    }
    *fx.local.plan_token.lock().unwrap() = Some(token);

    // A mutation for another generation is refused the same way.
    let view = fx.view().await;
    let (_, revision) = draft_basis(&view, &s.task);
    let (status, error) = fx
        .create(comment(
            &json!("stale"),
            &s.task,
            Some(revision),
            lines(1, 1),
        ))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error, unlinked);
}

#[tokio::test]
async fn plan_comments_keep_csrf_and_check_anchors() {
    let fx = Fixture::linked().await;
    let s = &fx.s;
    let (generation, revision) = draft_basis(&fx.view().await, &s.task);
    let comment = |item_url: &CidUrl, revision: Option<u64>, lines: Value| {
        comment(&generation, item_url, revision, lines)
    };

    // Writes keep the local CSRF check.
    let (status, _) = fx
        .local
        .send(
            Method::POST,
            &api(&s.plan, "/comments"),
            &fx.local.read_headers(),
            comment(&s.task, Some(revision), Value::Null),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let gone = plan_cid(&session(), "review-me", PlanItem::Task("gone".into()));
    let elsewhere = plan_cid(&session(), "other", PlanItem::Task("t1".into()));
    for (request, expected) in [
        (comment(&s.html, None, lines(1, 1)), StatusCode::BAD_REQUEST),
        (
            comment(&s.task, Some(revision), lines(1, 999)),
            StatusCode::BAD_REQUEST,
        ),
        (
            comment(&s.task, Some(revision), lines(3, 2)),
            StatusCode::BAD_REQUEST,
        ),
        (comment(&s.task, None, Value::Null), StatusCode::BAD_REQUEST),
        (
            comment(&s.unlinked, None, Value::Null),
            StatusCode::BAD_REQUEST,
        ),
        (
            comment(&s.task, Some(revision + 100), Value::Null),
            StatusCode::CONFLICT,
        ),
        (comment(&gone, Some(1), Value::Null), StatusCode::CONFLICT),
        (
            comment(&elsewhere, Some(revision), Value::Null),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (status, error) = fx.create(request.clone()).await;
        assert_eq!(status, expected, "{request}: {error}");
    }
}

#[tokio::test]
async fn plan_comments_quote_items_and_go_stale_on_edit() {
    let fx = Fixture::linked().await;
    let s = &fx.s;
    let view = fx.view().await;
    let (generation, revision) = draft_basis(&view, &s.task);

    // A line comment stores the server-derived quote; whole-item and attachment comments too.
    let line = item(&view, &s.task)["content"]
        .as_str()
        .unwrap()
        .lines()
        .position(|line| line == "Line two.")
        .unwrap() as u32
        + 1;
    let review = fx
        .created(comment(
            &generation,
            &s.task,
            Some(revision),
            lines(line, line + 1),
        ))
        .await;
    let line_comment = comments(&review)[0].clone();
    let anchor = &line_comment["anchor"]["plan"];
    assert_eq!(anchor["item_url"], s.task.to_string());
    assert_eq!(anchor["revision"], revision);
    assert_eq!(anchor["quote"]["text"], "Line two.\nLine three.\n");
    assert_eq!(line_comment["anchor"]["url"], view["page_url"]);
    fx.created(comment(&generation, &s.html, None, Value::Null))
        .await;
    let review = fx
        .created(comment(&generation, &s.task, Some(revision), Value::Null))
        .await;
    assert_eq!(comments(&review).len(), 3);

    // Editing the task makes the task comments stale; their quote is kept.
    let edited = plans::update_document(&s.kv, &s.task, |current| {
        Ok(current.replace("Line two.", "Line 2, revised."))
    })
    .await
    .unwrap();
    let view = fx.view().await;
    let id = line_comment["id"].as_str().unwrap();
    assert_eq!(
        view["stale_comments"][id],
        json!({"current_revision": edited.revision})
    );
    assert_eq!(view["stale_comments"].as_object().unwrap().len(), 2);
    let stored = comments(&view["review"])
        .iter()
        .find(|c| c["id"] == id)
        .unwrap();
    assert_eq!(
        stored["anchor"]["plan"]["quote"]["text"],
        "Line two.\nLine three.\n"
    );
    // Commenting against the old revision is now a conflict.
    let (status, _) = fx
        .create(comment(&generation, &s.task, Some(revision), Value::Null))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn comments_on_the_plan_index_quote_the_index() {
    let fx = Fixture::linked().await;
    let s = &fx.s;
    let index = s.plan.as_cid();
    let view = fx.view().await;
    let (generation, revision) = draft_basis(&view, index);
    let content = item(&view, index)["content"].as_str().unwrap().to_owned();
    let quote: String = content.lines().take(2).map(|l| format!("{l}\n")).collect();

    let review = fx
        .created(comment(&generation, index, Some(revision), lines(1, 2)))
        .await;
    let id = review["comment_id"]
        .as_str()
        .expect("comment_id")
        .to_owned();
    let created = comments(&review)
        .iter()
        .find(|c| c["id"] == id.as_str())
        .unwrap_or_else(|| panic!("no comment {id} in {review}"));
    let anchor = &created["anchor"]["plan"];
    assert_eq!(anchor["item_url"], index.to_string());
    assert_eq!(anchor["revision"], revision);
    assert_eq!(anchor["quote"]["text"], quote);
    assert_eq!(created["anchor"]["url"], view["page_url"]);

    // Once the index changes, a comment made against its old revision is a conflict.
    plans::update_document(&s.kv, index, |current| Ok(format!("{current}\nMore.\n")))
        .await
        .unwrap();
    let (status, error) = fx
        .create(comment(&generation, index, Some(revision), lines(1, 2)))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"], "plan_item_changed");
}

#[tokio::test]
async fn plan_comment_creates_replay_by_idempotency_key() {
    let fx = Fixture::linked().await;
    let (local, s) = (&fx.local, &fx.s);
    let (generation, _) = draft_basis(&fx.view().await, &s.task);
    let request = comment(&generation, &s.html, None, Value::Null);

    // A retried create with the same Idempotency-Key answers with the first result and
    // adds nothing; the same key for other content is refused.
    let mut keyed = local.write_headers();
    keyed.insert("idempotency-key", "plan-draft-1".parse().unwrap());
    let path = api(&s.plan, "/comments");
    let (status, first) = local
        .send(Method::POST, &path, &keyed, request.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["comment_id"], comments(&first)[0]["id"], "{first}");
    let (status, replayed) = local
        .send(Method::POST, &path, &keyed, request.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{replayed}");
    assert_eq!(
        (&first["replayed"], &replayed["replayed"]),
        (&json!(false), &json!(true))
    );
    for field in ["revision", "review", "comment_id"] {
        assert_eq!(replayed[field], first[field]);
    }
    assert_eq!(comments(&first).len(), 1);
    let mut other_body = request;
    other_body["body"] = json!("Something else.");
    let (status, error) = local.send(Method::POST, &path, &keyed, other_body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{error}");
    assert_eq!(error["error"], "idempotency_key_reused");
    assert_eq!(comments(&fx.view().await["review"]).len(), 1);
}

#[tokio::test]
async fn item_comments_need_the_plan_index() {
    let fx = Fixture::linked().await;
    let s = &fx.s;
    let view = fx.view().await;
    let (generation, revision) = draft_basis(&view, &s.task);
    let (_, index_revision) = draft_basis(&view, s.plan.as_cid());

    // A plan deletion that stopped partway can leave a task without its index; the plan view
    // can't show a comment on it, so none is saved.
    plans::delete_document(&s.kv, s.plan.as_cid())
        .await
        .unwrap();
    let (status, error) = fx
        .create(comment(&generation, &s.task, Some(revision), Value::Null))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["error"], "plan_not_found");
    // A comment on the missing index itself gets the same answer.
    let (status, error) = fx
        .create(comment(
            &generation,
            s.plan.as_cid(),
            Some(index_revision),
            Value::Null,
        ))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["error"], "plan_not_found");
}

#[tokio::test]
async fn plan_comment_lifecycle_runs_against_the_plan_target() {
    let fx = Fixture::linked().await;
    let s = &fx.s;
    let (generation, _, id) = fx.task_comment().await;
    let review = fx
        .created(comment(&generation, &s.html, None, Value::Null))
        .await;
    let other = review["comment_id"].as_str().unwrap().to_owned();
    assert_ne!(other, id);
    let find = |review: &Value, id: &str| {
        comments(review)
            .iter()
            .find(|c| c["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("no comment {id} in {review}"))
    };
    let version = |review: &Value| find(review, &id)["version"].clone();

    // Edit, reply, complete, delete and submit run against the plan target, and each change
    // is what a fresh read of the plan review returns.
    let stored = || async { fx.view().await["review"].clone() };
    let path = |suffix: &str| format!("/comments/{id}{suffix}");
    let body = json!({"generation": generation, "content_version": 1, "body": "Edited."});
    let review = fx.write(Method::PATCH, &path(""), body).await;
    assert_eq!(find(&stored().await, &id)["body"], "Edited.");
    let body = json!({"generation": generation, "version": version(&review), "body": "Reply."});
    let review = fx.write(Method::POST, &path("/replies"), body).await;
    let replies = find(&stored().await, &id)["replies"].clone();
    assert_eq!(replies.as_array().map(Vec::len), Some(1), "{replies}");
    assert_eq!(replies[0]["body"], "Reply.");
    let body = json!({"generation": generation, "version": version(&review), "completed": true});
    fx.write(Method::PUT, &path("/completed"), body).await;
    assert_eq!(find(&stored().await, &id)["completed"], true);
    let body = json!({"generation": generation, "content_version": 1});
    let review = fx
        .write(Method::DELETE, &format!("/comments/{other}"), body)
        .await;
    let ids = |review: &Value| {
        comments(review)
            .iter()
            .map(|c| c["id"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&stored().await), vec![json!(id)]);
    let selected = comments(&review)
        .iter()
        .map(|c| json!({"id": c["id"], "content_version": c["content_version"]}))
        .collect::<Vec<_>>();
    let body = json!({
        "generation": generation,
        "expected_revision": review["revision"],
        "selected": selected,
    });
    fx.write(Method::POST, "/submit", body).await;
    let reviewers = stored().await["review"]["reviewers"].clone();
    let ready: Vec<&Value> = reviewers.as_object().unwrap().values().collect();
    assert_eq!(ready.len(), 1, "{reviewers}");
    assert_eq!(ready[0]["selected"], json!(selected), "{reviewers}");

    // A malformed comment id is a bad request, not a missing comment.
    let path = api(&s.plan, "/comments/Not_An_Id");
    let body = json!({"generation": generation, "content_version": 1, "body": "x"});
    let (status, error) = fx
        .local
        .send(Method::PATCH, &path, &fx.local.write_headers(), body)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
}

#[tokio::test]
async fn plan_pages_serve_the_spa_shell_for_an_encoded_plan_url() {
    let fx = Fixture::linked().await;
    let (local, s) = (&fx.local, &fx.s);

    let page = page(&s.plan);
    assert!(page.contains("%252F"), "{page}");
    // The shell needs no token: the page reads it from its own URL.
    let mut no_token = local.read_headers();
    no_token.remove("x-review-token");
    let response = call(&local.app, Method::GET, &page, &no_token, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::X_FRAME_OPTIONS], "DENY");
    assert_eq!(
        response.headers()[header::CONTENT_SECURITY_POLICY],
        format!("img-src 'self' data: blob: http://{}", fx.attachment_host()).as_str()
    );
    let html = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let html = String::from_utf8(html.to_vec()).unwrap();
    assert!(html.contains("<base href=\""), "{html}");

    // The API under the same encoding resolves the same plan.
    let (status, view) = local.get(&api(&s.plan, "")).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["plan_url"], s.plan.to_string());

    // Decoding twice (or not encoding the agent segment) names no plan.
    let raw = format!("/plans/{}", s.plan.to_string().replace('/', "%2F"));
    let response = fx.read(&raw).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{raw}");
}

#[tokio::test]
async fn missing_plan_buckets_leave_diff_review_working() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let local = Local::start(&f, instances(&f), token_file(&f)).await;
    local.ready().await;
    let plan = plan_url("review-me");
    link(&local, &plan).await;

    let (status, error) = local.get(&api(&plan, "")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{error}");
    assert_eq!(error["error"], "plan_store_unavailable");
    assert!(harnx_blob_store::optional_plans_bucket(&f.js)
        .await
        .unwrap()
        .is_none());

    let (status, comparison) = local.get(COMPARE).await;
    assert_eq!(status, StatusCode::OK, "{comparison}");
    let (status, review) = local.get(&review_path(&comparison, "")).await;
    assert_eq!(status, StatusCode::OK, "{review}");

    // Plan registrations live in their own key space next to commit registrations.
    let registrations = Registrations::open(&f.js, 1, Duration::from_secs(86400))
        .await
        .unwrap();
    let target = target(&plan);
    let row = Registration {
        v: 1,
        storage_key: "a".repeat(64),
        session_id: "abcDEF".into(),
        agent: Some("pantheon/daedalus".into()),
        cluster: "__local__".into(),
        route: Route::Cluster,
        generation: "g1".into(),
        session_created_at: chrono::Utc::now(),
        registered_at: chrono::Utc::now().to_rfc3339(),
    };
    registrations.put_for(&target, &row).await.unwrap();
    assert_eq!(
        registrations
            .get_for(&target, &row.storage_key)
            .await
            .unwrap(),
        Some(row.clone())
    );
    assert_eq!(registrations.list_for(&target).await.unwrap(), vec![row]);
    let other = ReviewTarget::Plan {
        plan_url: plan_cid(&session(), "other", PlanItem::Index).to_string(),
    };
    assert!(registrations.list_for(&other).await.unwrap().is_empty());
}

/// Every plan handler takes the verified browser, so mounting the plan router without
/// `AccessMode::protect` refuses requests instead of serving them.
#[tokio::test]
async fn plan_routes_refuse_requests_without_the_access_layer() {
    let fx = Fixture::start().await;
    let (local, s) = (&fx.local, &fx.s);
    link(local, &s.plan).await;
    let runtime = &local.runtime;
    let bare = harnx_review::reviews::api::plan::PlanReviewState {
        service: runtime.service.clone(),
        store: runtime.store.clone(),
        plans: runtime.plans.clone(),
        access: runtime.plan_access.clone(),
    }
    .router();
    let headers = local.read_headers();
    for path in [api(&s.plan, ""), api(&s.plan, "/feedback")] {
        let response = call(&bare, Method::GET, &path, &headers, None).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
    // The same requests through the production router are served.
    for path in [api(&s.plan, ""), api(&s.plan, "/feedback")] {
        let (status, body) = local.get(&path).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
    }
}
