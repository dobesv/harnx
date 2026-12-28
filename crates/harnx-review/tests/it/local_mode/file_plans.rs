// SPDX-License-Identifier: MIT OR Apache-2.0

//! Plan reviews of local files, through the browser API of an instance without NATS.

use super::{
    file_store,
    plan_api::{api, comment, comments, draft_basis, item, lines, link},
    Local,
};
use crate::nats_auth::fixture::AuthFixture;
use axum::http::{Method, StatusCode};
use harnx_core::cid_url::CidUrl;
use harnx_review::{
    auth::config::OAuthProvider,
    plan_source::{PlanRoots, PlanUrl},
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const INDEX: &str = "# Ship it\n\nGoals.\n";
const NOTE: &str = "Line one.\nLine two.\nLine three.\n";

/// An instance with a linked plan of two files.
pub(super) struct Fixture {
    local: Local,
    pub(super) plan: PlanUrl,
    pub(super) note: CidUrl,
    pub(super) f: AuthFixture,
}

impl Fixture {
    pub(super) async fn linked() -> Self {
        let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
        let local = file_store::start(&f).await;
        std::fs::write(f.git.root.path().join("plan.md"), INDEX).unwrap();
        std::fs::write(note_path(&f), NOTE).unwrap();
        let plan = register(&local, f.git.root.path()).await;
        link(&local, &plan).await;
        let note = CidUrl::parse(&format!("{plan}/notes/open-questions")).unwrap();
        Self {
            local,
            plan,
            note,
            f,
        }
    }

    pub(super) async fn view(&self) -> Value {
        let (status, view) = self.local.get(&api(&self.plan, "")).await;
        assert_eq!(status, StatusCode::OK, "{view}");
        view
    }

    /// Reads the plan on another instance, with the same token.
    async fn view_on(&self, other: &Local) -> (StatusCode, Value) {
        *other.plan_token.lock().unwrap() = self.local.plan_token.lock().unwrap().clone();
        other.get(&api(&self.plan, "")).await
    }

    pub(super) async fn post(&self, suffix: &str, request: Value) -> (StatusCode, Value) {
        let headers = self.local.write_headers();
        self.local
            .send(Method::POST, &api(&self.plan, suffix), &headers, request)
            .await
    }

    /// Comments on the note's second line at `revision`, which must succeed.
    pub(super) async fn note_comment(&self, generation: &Value, revision: u64) -> Value {
        let request = comment(generation, &self.note, Some(revision), lines(2, 2));
        let (status, review) = self.post("/comments", request).await;
        assert_eq!(status, StatusCode::OK, "{review}");
        review
    }
}

pub(super) fn note_path(f: &AuthFixture) -> PathBuf {
    f.git.root.path().join("Open Questions.md")
}

async fn register(local: &Local, dir: &Path) -> PlanUrl {
    let plans = local.runtime.file_plans.as_ref().unwrap();
    let paths = ["plan.md", "Open Questions.md"].map(PathBuf::from);
    let roots = PlanRoots::open(dir, &[]).unwrap();
    plans.register(dir, &paths, &roots).await.unwrap()
}

#[tokio::test]
async fn a_file_plan_is_read_commented_and_submitted_in_the_browser_api() {
    let fx = Fixture::linked().await;
    let view = fx.view().await;
    assert_eq!(view["plan_url"], fx.plan.to_string());
    let version = view["plan_version"].as_str().unwrap();
    assert!(version.starts_with("v1-file-"), "{version}");
    assert_eq!(view["items"].as_array().unwrap().len(), 2);
    assert_eq!(view["attachments"], json!([]));
    let index = item(&view, fx.plan.as_cid());
    assert_eq!(index["kind"], "index");
    assert_eq!(index["title"], "Ship it");
    assert_eq!(index["content"], INDEX);
    let note = item(&view, &fx.note);
    assert_eq!(note["kind"], "note");
    assert_eq!(note["content"], NOTE);

    let (generation, revision) = draft_basis(&view, &fx.note);
    let review = fx.note_comment(&generation, revision).await;
    assert_eq!(fx.view().await["stale_comments"], json!({}));
    let selected: Vec<_> = comments(&review)
        .iter()
        .map(|c| json!({"id": c["id"], "content_version": c["content_version"]}))
        .collect();
    let request = json!({
        "generation": generation,
        "expected_revision": review["revision"],
        "selected": selected,
    });
    let (status, submitted) = fx.post("/submit", request).await;
    assert_eq!(status, StatusCode::OK, "{submitted}");

    let (status, feedback) = fx.local.get(&api(&fx.plan, "/feedback")).await;
    assert_eq!(status, StatusCode::OK, "{feedback}");
    let submitted = feedback["comments"].as_array().unwrap();
    assert_eq!(submitted.len(), 1, "{feedback}");
    let anchor = &submitted[0]["anchor"]["plan"];
    assert_eq!(anchor["item_url"], fx.note.to_string());
    assert_eq!(anchor["revision"], revision);
    assert_eq!(anchor["quote"]["text"], "Line two.\n");
}

#[tokio::test]
async fn a_comment_on_an_edited_file_is_reported_stale() {
    let fx = Fixture::linked().await;
    let (generation, revision) = draft_basis(&fx.view().await, &fx.note);
    let review = fx.note_comment(&generation, revision).await;
    let id = review["comment_id"].as_str().unwrap();

    std::fs::write(note_path(&fx.f), "Line one.\nLine 2, revised.\n").unwrap();
    let view = fx.view().await;
    let (_, edited) = draft_basis(&view, &fx.note);
    assert_ne!(edited, revision);
    assert_eq!(
        view["stale_comments"],
        json!({id: {"current_revision": edited}})
    );
    let stored = &comments(&view["review"])[0]["anchor"]["plan"];
    assert_eq!(stored["quote"]["text"], "Line two.\n");

    let request = comment(&generation, &fx.note, Some(revision), lines(2, 2));
    let (status, error) = fx.post("/comments", request).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"], "plan_item_changed");
}

#[tokio::test]
async fn the_plan_page_needs_the_review_token() {
    let fx = Fixture::linked().await;
    let unknown = PlanUrl::parse(&format!("cid:plan:files/{}/x", "0".repeat(32))).unwrap();
    let missing = fx.local.get(&api(&unknown, "")).await;
    assert_eq!(missing.0, StatusCode::NOT_FOUND);
    *fx.local.plan_token.lock().unwrap() = None;
    assert_eq!(fx.local.get(&api(&fx.plan, "")).await, missing);
}

#[tokio::test]
async fn a_second_instance_on_the_same_store_serves_the_plan() {
    let fx = Fixture::linked().await;
    let second = file_store::start(&fx.f).await;
    let (status, view) = fx.view_on(&second).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["items"], fx.view().await["items"]);
}

/// It shares the store, so it has the plan's record and token.
#[tokio::test]
async fn an_instance_in_another_directory_does_not_serve_the_plan() {
    let fx = Fixture::linked().await;
    let elsewhere = tempfile::tempdir().unwrap();
    let roots = PlanRoots::open(elsewhere.path(), &[]).unwrap();
    let second = file_store::start_within(&fx.f, roots).await;
    let (status, error) = fx.view_on(&second).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
    assert_eq!(error["error"], "plan_not_found");
}

#[tokio::test]
async fn viewing_a_plan_renews_its_record() {
    let fx = Fixture::linked().await;
    file_store::age_plan_record(&fx.f).await;
    fx.view().await;
    file_store::assert_plan_record_renewed(&fx.f).await;
}
