// SPDX-License-Identifier: MIT OR Apache-2.0

//! `reviews_link_plan`, plan-targeted `reviews_reply` / `reviews_resolve`, and
//! `reviews_feedback`.

use super::{message, Harness, OTHER_KEY};
use crate::{
    local_mode::plan_api::{api, plan_cid, seed, session, Seeded},
    nats_auth::fixture::AuthFixture,
};
use axum::http::{Method, StatusCode};
use harnx_core::cid_url::{CidUrl, PlanItem};
use harnx_review::{
    access::AccessMode,
    auth::config::OAuthProvider,
    model::ReviewTarget,
    plan_source::PlanUrl,
    reviews::registrations::Registrations,
    tools::{ReviewTools, ToolDeps},
};
use harnx_toolset::ToolInvokeError;
use serde_json::{json, Value};

/// The `token` query parameter of a `reviews_link_plan` result's link.
pub(in crate::local_mode) fn link_token(linked: &Value) -> String {
    let url = url::Url::parse(linked["url"].as_str().unwrap()).unwrap();
    let mut pairs = url.query_pairs();
    let (name, token) = pairs.next().expect("the link carries a token");
    assert_eq!(name, "token");
    assert!(pairs.next().is_none(), "{url}");
    token.into_owned()
}

impl Harness {
    pub(in crate::local_mode) async fn link_plan(
        &self,
        storage_key: &str,
        plan: &PlanUrl,
    ) -> Result<Value, ToolInvokeError> {
        let linked = self
            .call(
                storage_key,
                "link_plan",
                json!({"plan_url": plan.to_string()}),
            )
            .await?;
        // The page reads its token from the link; the test browser does the same.
        *self.local.plan_token.lock().unwrap() = Some(link_token(&linked));
        Ok(linked)
    }

    /// Links `storage_key` to `plan` and returns the draft basis for its comments.
    pub(in crate::local_mode) async fn plan_draft<'a>(
        &self,
        storage_key: &str,
        plan: &'a PlanUrl,
    ) -> PlanDraft<'a> {
        let linked = self.link_plan(storage_key, plan).await.unwrap();
        PlanDraft {
            plan,
            generation: linked["generation"].clone(),
        }
    }

    /// The current KV revision of a plan item, as the review page reads it.
    pub(in crate::local_mode) async fn item_revision(&self, plan: &PlanUrl, item: &CidUrl) -> u64 {
        let (status, view) = self.local.get(&api(plan, "")).await;
        assert_eq!(status, StatusCode::OK, "{view}");
        view["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["url"] == item.to_string())
            .unwrap()["revision"]
            .as_u64()
            .unwrap()
    }

    /// Adds a comment through the plan routes; returns its id and version.
    pub(in crate::local_mode) async fn plan_comment(
        &self,
        draft: &PlanDraft<'_>,
        comment: PlanComment<'_>,
    ) -> (String, u64) {
        let (status, review) = self
            .local
            .send(
                Method::POST,
                &api(draft.plan, "/comments"),
                &self.local.write_headers(),
                json!({
                    "generation": draft.generation,
                    "body": comment.body,
                    "item_url": comment.item.to_string(),
                    "revision": comment.revision,
                    "lines": comment.lines,
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{review}");
        let comment = review["review"]["comments"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()
            .clone();
        (
            comment["id"].as_str().unwrap().to_owned(),
            comment["version"].as_u64().unwrap(),
        )
    }

    /// Submits `selected` (comment ids) as the token owner's ready selection.
    pub(in crate::local_mode) async fn plan_submit(&self, plan: &PlanUrl, selected: &[&str]) {
        let (status, view) = self.local.get(&api(plan, "")).await;
        assert_eq!(status, StatusCode::OK, "{view}");
        let review = &view["review"];
        let selected: Vec<Value> = review["review"]["comments"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| selected.contains(&c["id"].as_str().unwrap()))
            .map(|c| json!({"id": c["id"], "content_version": c["content_version"]}))
            .collect();
        let (status, body) = self
            .local
            .send(
                Method::POST,
                &api(plan, "/submit"),
                &self.local.write_headers(),
                json!({
                    "generation": review["review"]["generation"],
                    "expected_revision": review["revision"],
                    "selected": selected,
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    /// Rewrites `storage_key`'s plan row as if it was linked at an earlier `generation`.
    pub(in crate::local_mode) async fn put_stale_plan(
        &self,
        plan: &PlanUrl,
        storage_key: &str,
        generation: &str,
    ) {
        let registrations = Registrations::open(&self.js, 1, super::RETENTION)
            .await
            .unwrap();
        let target = plan_target(plan);
        let mut row = registrations
            .get_for(&target, storage_key)
            .await
            .unwrap()
            .unwrap();
        row.generation = generation.into();
        registrations.put_for(&target, &row).await.unwrap();
    }
}

/// The plan and review generation that comments are written against.
pub(in crate::local_mode) struct PlanDraft<'a> {
    pub(in crate::local_mode) plan: &'a PlanUrl,
    pub(in crate::local_mode) generation: Value,
}

/// One comment for [`Harness::plan_comment`].
pub(in crate::local_mode) struct PlanComment<'a> {
    body: &'a str,
    item: &'a CidUrl,
    revision: Option<u64>,
    lines: Value,
}

impl<'a> PlanComment<'a> {
    /// A comment on a whole item; `revision` is `None` for attachments.
    pub(in crate::local_mode) fn whole(
        body: &'a str,
        item: &'a CidUrl,
        revision: Option<u64>,
    ) -> Self {
        Self {
            body,
            item,
            revision,
            lines: Value::Null,
        }
    }

    /// A comment on one line of a plan item.
    pub(in crate::local_mode) fn line(
        body: &'a str,
        item: &'a CidUrl,
        revision: u64,
        line: u32,
    ) -> Self {
        Self {
            body,
            item,
            revision: Some(revision),
            lines: json!({"start": line, "end": line}),
        }
    }
}

/// A harness with the seeded plan and one local session, keyed `local-1`.
async fn with_local_session(f: &AuthFixture) -> (Harness, Seeded, String) {
    let (h, s) = plan_harness(f).await;
    let key = h.local_session("local-1").await;
    (h, s, key)
}

/// A started harness with the plan from [`seed`] stored.
pub(in crate::local_mode) async fn plan_harness(f: &AuthFixture) -> (Harness, Seeded) {
    let h = Harness::new(f, None).await;
    h.local.ready().await;
    let s = seed(&f.js).await;
    (h, s)
}

pub(in crate::local_mode) fn plan_target(plan: &PlanUrl) -> ReviewTarget {
    ReviewTarget::Plan {
        plan_url: plan.to_string(),
    }
}

fn plan_thread(draft: &PlanDraft<'_>, comment: &str, version: u64) -> Value {
    json!({
        "plan_url": draft.plan.to_string(),
        "comment_id": comment,
        "generation": draft.generation,
        "version": version,
    })
}

#[tokio::test]
async fn link_plan_registers_the_session_and_returns_the_plan_page() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let (h, s, key) = with_local_session(&f).await;

    let linked = h.link_plan(&key, &s.plan).await.unwrap();
    let encoded = api(&s.plan, "").replace("/api/plans/", "plans/");
    assert_eq!(linked["plan_url"], s.plan.to_string());
    let token = link_token(&linked);
    assert_eq!(
        linked["url"],
        format!("{}{encoded}?token={token}", h.local.base())
    );
    // The review document and its URL never carry the token.
    let review = h
        .local
        .runtime
        .store
        .read(&plan_target(&s.plan))
        .await
        .unwrap()
        .unwrap();
    assert!(!review.review.url.contains(&token));
    assert_eq!(review.review.url, format!("{}{encoded}", h.local.base()));
    let generation = linked["generation"].as_str().unwrap();
    let registrations = Registrations::open(&h.js, 1, super::RETENTION)
        .await
        .unwrap();
    let row = registrations
        .get_for(&plan_target(&s.plan), &key)
        .await
        .unwrap()
        .expect("link_plan registers the caller");
    assert_eq!(row.generation, generation);
    // The page now serves the plan.
    let (status, view) = h.local.get(&api(&s.plan, "")).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["review"]["review"]["generation"], generation);

    // Linking again reuses the review document.
    let again = h.link_plan(&key, &s.plan).await.unwrap();
    assert_eq!(again["generation"], generation);

    // Task URLs, malformed URLs and plans that don't exist are refused.
    for (plan_url, expected) in [
        (s.task.to_string(), "invalid_request"),
        ("cid:plan:nope".to_owned(), "invalid_request"),
        (
            plan_cid(&session(), "ghost", PlanItem::Index).to_string(),
            "plan_not_found",
        ),
    ] {
        let error = message(
            h.call(&key, "link_plan", json!({"plan_url": plan_url}))
                .await,
        );
        assert!(error.starts_with(expected), "{plan_url}: {error}");
    }
    let error = message(
        h.call(
            &key,
            "link_plan",
            json!({"plan_url": s.plan.to_string(), "extra": 1}),
        )
        .await,
    );
    assert!(error.starts_with("invalid_request"), "{error}");
    // Unrelated sessions that never linked aren't registered.
    assert!(registrations
        .get_for(&plan_target(&s.plan), OTHER_KEY)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn plan_reply_and_resolve_check_target_link_generation_and_incarnation() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let (h, s, key) = with_local_session(&f).await;
    let draft = h.plan_draft(&key, &s.plan).await;
    let revision = h.item_revision(&s.plan, &s.task).await;
    let (submitted, version) = h
        .plan_comment(
            &draft,
            PlanComment::line("Clarify step two.", &s.task, revision, 2),
        )
        .await;
    let (private, private_version) = h
        .plan_comment(&draft, PlanComment::whole("draft", &s.html, None))
        .await;
    h.plan_submit(&s.plan, &[&submitted]).await;

    // Exactly one review: neither, both, or half a pushed head are refused.
    let mut reply = plan_thread(&draft, &submitted, version);
    reply["body"] = json!("Done.");
    let mut neither = reply.clone();
    neither.as_object_mut().unwrap().remove("plan_url");
    let mut both = reply.clone();
    both["repo_id"] = json!(1);
    both["head_sha"] = json!("a".repeat(40));
    let mut half = reply.clone();
    half["head_sha"] = json!("a".repeat(40));
    for args in [neither, both, half] {
        let error = message(h.call(&key, "reply", args.clone()).await);
        assert!(
            error.starts_with("invalid_request") && error.contains("exactly one review"),
            "{args}: {error}"
        );
    }
    // Another session never linked this plan.
    assert!(
        message(h.call(OTHER_KEY, "reply", reply.clone()).await).starts_with("session_not_linked")
    );
    // Drafts stay private.
    let mut draft_reply = plan_thread(&draft, &private, private_version);
    draft_reply["body"] = json!("hi");
    assert!(message(h.call(&key, "reply", draft_reply).await).starts_with("comment_not_submitted"));

    let replied = h.call(&key, "reply", reply.clone()).await.unwrap();
    assert_eq!(replied["ok"], true);
    let new_version = replied["version"].as_u64().unwrap();
    assert!(new_version > version);
    let resolved = h
        .call(
            &key,
            "resolve",
            plan_thread(&draft, &submitted, new_version),
        )
        .await
        .unwrap();
    assert_eq!(resolved["ok"], true);
    let (_, view) = h.local.get(&api(&s.plan, "")).await;
    let stored = view["review"]["review"]["comments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == submitted.as_str())
        .unwrap()
        .clone();
    assert_eq!(stored["replies"][0]["body"], "Done.");
    assert_eq!(
        stored["replies"][0]["author"],
        json!({"kind": "machine", "principal": "harnx.pantheon.atlas.abc123"})
    );
    assert_eq!(stored["completed"], true, "{stored}");
    let current = stored["version"].as_u64().unwrap();

    // A row from an older generation is ignored.
    h.put_stale_plan(&s.plan, &key, "older-generation").await;
    let reopen = || {
        let mut args = plan_thread(&draft, &submitted, current);
        args["completed"] = json!(false);
        args
    };
    assert!(message(h.call(&key, "resolve", reopen()).await).starts_with("session_not_linked"));
    let mut old = reopen();
    old["generation"] = json!("older-generation");
    assert!(message(h.call(&key, "resolve", old).await).starts_with("session_not_linked"));

    // A session recreated under the same key after linking is a different session.
    h.link_plan(&key, &s.plan).await.unwrap();
    h.call(&key, "resolve", reopen()).await.unwrap();
    h.recreate_session(&key).await;
    let mut again = plan_thread(&draft, &submitted, current + 1);
    again["completed"] = json!(true);
    assert!(message(h.call(&key, "resolve", again).await).starts_with("session_not_linked"));
}

async fn native_plan_feedback(h: &Harness, key: &str, args: Value) -> (String, Value, usize) {
    let mut text = String::new();
    let mut pages = 0;
    let mut pinned = Value::Null;
    loop {
        let page = h
            .call(key, "feedback", {
                let mut a = args.clone();
                a["byte_offset"] = json!(text.len());
                if !pinned.is_null() {
                    a["revision"] = pinned.clone();
                }
                a
            })
            .await
            .unwrap();
        assert_eq!(page["byte_offset"], text.len());
        assert!(serde_json::to_vec(&page).unwrap().len() <= 32 * 1024);
        pinned = page["revision"].clone();
        text.push_str(page["text"].as_str().unwrap());
        pages += 1;
        match page["next_byte_offset"].as_u64() {
            Some(next) => assert_eq!(next as usize, text.len()),
            None => {
                assert_eq!(page["total_bytes"].as_u64().unwrap(), text.len() as u64);
                break;
            }
        }
    }
    (text, pinned, pages)
}

async fn http_plan_feedback(
    h: &Harness,
    plan: &PlanUrl,
    generation: &str,
    pinned: &Value,
) -> String {
    let mut text = String::new();
    let mut next = 0;
    loop {
        let path = format!(
            "{}?generation={generation}&revision={pinned}&byte_offset={next}",
            api(plan, "/feedback")
        );
        let (status, page) = h.local.get(&path).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        assert!(serde_json::to_vec(&page).unwrap().len() <= 32 * 1024);
        assert_eq!(page["generation"], generation);
        assert_eq!(&page["revision"], pinned);
        assert_eq!(page["byte_offset"], text.len());
        text.push_str(page["text"].as_str().unwrap());
        match page["next_byte_offset"].as_u64() {
            Some(n) => {
                assert_eq!(n as usize, text.len());
                next = n;
            }
            None => {
                assert_eq!(page["total_bytes"], text.len());
                break;
            }
        }
    }
    text
}

#[tokio::test]
async fn plan_feedback_pages_submitted_feedback_for_linked_sessions() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let (h, s, key) = with_local_session(&f).await;
    let bodies: Vec<String> = ["a", "b", "c", "d", "é"]
        .iter()
        .map(|letter| letter.repeat(15 * 1024 / letter.len()))
        .collect();
    let draft = h.plan_draft(&key, &s.plan).await;
    let revision = h.item_revision(&s.plan, &s.task).await;
    let mut ids = Vec::new();
    for body in &bodies {
        let (id, _) = h
            .plan_comment(&draft, PlanComment::line(body, &s.task, revision, 2))
            .await;
        ids.push(id);
    }
    let (private, _) = h
        .plan_comment(&draft, PlanComment::whole("private draft", &s.html, None))
        .await;
    let submitted: Vec<&str> = ids.iter().map(String::as_str).collect();
    h.plan_submit(&s.plan, &submitted).await;
    let args = |comment_id: Option<&str>, byte_offset: u64| {
        let mut args = json!({
            "plan_url": draft.plan.to_string(),
            "generation": draft.generation,
            "byte_offset": byte_offset,
        });
        if let Some(comment_id) = comment_id {
            args["comment_id"] = json!(comment_id);
        }
        args
    };

    let (text, pinned, pages) = native_plan_feedback(&h, &key, args(None, 0)).await;
    assert!(pages > 1, ">64 KiB of feedback takes more than one page");
    for (id, body) in ids.iter().zip(&bodies) {
        assert!(text.contains(id.as_str()), "{id} missing");
        assert!(text.contains(body.as_str()), "a body was cut");
    }
    let decoded: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(decoded["plan_url"], s.plan.to_string());
    assert!(!text.contains("private draft"), "drafts stay private");
    assert!(!text.contains("[cut short"));

    let http_text =
        http_plan_feedback(&h, &s.plan, draft.generation.as_str().unwrap(), &pinned).await;
    assert_eq!(http_text, text);

    // A comment-only small read retains its structured shape.
    let mut one_args = args(Some(&ids[1]), 0);
    one_args.as_object_mut().unwrap().remove("byte_offset");
    let one = h.call(&key, "feedback", one_args).await.unwrap();
    assert_eq!(one["comments"].as_array().unwrap().len(), 1);
    assert_eq!(one["comments"][0]["body"], bodies[1]);

    // Drafts, unknown comments and offsets past the end are refused.
    for comment in [private.as_str(), "nope"] {
        let error = message(h.call(&key, "feedback", args(Some(comment), 0)).await);
        assert!(
            error.contains("not a submitted comment"),
            "{comment}: {error}"
        );
    }
    let error = message(
        h.call(&key, "feedback", args(None, text.len() as u64 + 1))
            .await,
    );
    assert!(error.starts_with("invalid_request"), "{error}");
    // Even a reply changes the pinned snapshot. No text is returned for a stale continuation.
    let thread_version = decoded["comments"][0]["version"].as_u64().unwrap();
    let mut reply = plan_thread(&draft, &ids[0], thread_version);
    reply["body"] = json!("answered");
    h.call(&key, "reply", reply).await.unwrap();
    let mut stale_revision = args(None, 1);
    stale_revision["revision"] = pinned.clone();
    assert!(message(h.call(&key, "feedback", stale_revision).await).starts_with("feedback_changed"));
    // Sessions that never linked the plan, and stale generations, read nothing.
    assert!(message(h.call(OTHER_KEY, "feedback", args(None, 0)).await)
        .starts_with("session_not_linked"));
    let mut stale = args(None, 0);
    stale["generation"] = json!("older-generation");
    assert!(message(h.call(&key, "feedback", stale).await).starts_with("session_not_linked"));
}

#[tokio::test]
async fn link_plan_refuses_paths_on_nats() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let (h, s, key) = with_local_session(&f).await;
    let plan_url = s.plan.to_string();
    for args in [
        json!({"paths": ["plan.md"]}),
        json!({"paths": ["plan.md"], "plan_url": plan_url}),
    ] {
        let refused = message(h.call(&key, "link_plan", args).await);
        assert_eq!(refused, "invalid_request: paths needs the file store");
    }
}

/// Harnx sessions see the errors of a tool that only knows `plan_url`.
#[tokio::test]
async fn link_plan_argument_errors_on_nats_name_plan_url_only() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let (h, s, key) = with_local_session(&f).await;
    let plan_url = s.plan.to_string();
    for (args, expected) in [
        (
            json!({"plan_url": plan_url, "extra": 1}),
            "unknown field `extra`, expected `plan_url`",
        ),
        (
            json!({"plan_url": plan_url, "paths": null}),
            "unknown field `paths`, expected `plan_url`",
        ),
        (
            json!({"plan_url": null}),
            "invalid type: null, expected a string",
        ),
        (json!({}), "missing field `plan_url`"),
    ] {
        let refused = message(h.call(&key, "reviews_link_plan", args).await);
        assert_eq!(refused, format!("invalid_request: {expected}"));
    }
}

#[tokio::test]
async fn an_unknown_tool_is_named_as_it_was_called() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let (h, _, key) = with_local_session(&f).await;
    for name in ["foo", "reviews_foo"] {
        let refused = message(h.call(&key, name, json!({})).await);
        assert_eq!(refused, format!("unknown reviews tool: {name}"));
    }
}

#[tokio::test]
async fn hosted_tools_link_plans_with_a_token() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let local = super::Local::start(&f, super::instances(&f), super::token_file(&f)).await;
    local.ready().await;
    let s = seed(&f.js).await;
    let client = async_nats::connect(f.nats_url()).await.unwrap();
    let tools = ReviewTools::open(ToolDeps {
        service: local.runtime.service.clone(),
        store: local.runtime.store.clone(),
        nats: client.clone(),
        replicas: 1,
        retention: super::RETENTION,
        access: AccessMode::OAuth(f.auth().await),
        session_cluster: None,
        plans: local.runtime.plans.clone(),
    })
    .await
    .unwrap();
    let h = Harness {
        js: async_nats::jetstream::new(client.clone()),
        local,
        tools,
        client,
    };
    let key = h.local_session("local-1").await;
    let linked = h.link_plan(&key, &s.plan).await.unwrap();
    let token = link_token(&linked);
    // Linking again within the generation returns the same link.
    let again = h.link_plan(&key, &s.plan).await.unwrap();
    assert_eq!(link_token(&again), token);
    let (status, view) = h.local.get(&api(&s.plan, "")).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert!(!view.to_string().contains(&token));
    assert!(!view["page_url"].as_str().unwrap().contains("token"));
}
