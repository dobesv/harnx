// SPDX-License-Identifier: MIT OR Apache-2.0

mod agent_feedback;
mod agent_replies;
mod anchors;
mod boundaries;
pub(crate) mod events;
pub(crate) mod fixture;
mod idempotency;
mod metrics;
mod open;
mod preparing;
mod provenance;
mod races;
mod readiness;
mod storage;
mod threads;
mod throttle;
mod viewed;

use axum::http::{Method, StatusCode};
use fixture::{selection, submit_body, ReviewFixture};
use serde_json::json;

#[tokio::test]
async fn two_replicas_first_open_shared_saves_and_submitted_only_agent_feedback() {
    let f = ReviewFixture::new().await;
    let missing = f.feedback().await;
    assert_eq!(missing["review_exists"], false);
    assert_eq!(missing["ready"], false);
    assert_eq!(missing["comments"], json!([]));
    let (a, b) = tokio::join!(f.compare(&f.a, &f.alice), f.compare(&f.b, &f.alice_b));
    assert_eq!(
        a["review"]["review"]["generation"],
        b["review"]["review"]["generation"]
    );
    let saved = f
        .comment(&f.b, &f.alice_b, &a, "shared but not ready")
        .await;
    let read = f.read(&f.a, &f.bob).await;
    assert_eq!(read, saved);
    assert_eq!(f.feedback().await["comments"], json!([]));
    let id = saved["review"]["comments"][0]["id"].as_str().unwrap();
    let edit =
        json!({"generation":saved["review"]["generation"],"content_version":1,"body":"stolen"});
    let denied = f
        .request(
            &f.a,
            Method::PATCH,
            &f.comment_path(id),
            f.bob.write(),
            Some(edit),
        )
        .await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let denied = f
        .request(
            &f.b,
            Method::POST,
            &f.endpoint("/submit"),
            f.bob.write(),
            Some(submit_body(
                &saved,
                selection(saved["review"]["comments"].as_array().unwrap()),
            )),
        )
        .await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let selected = selection(saved["review"]["comments"].as_array().unwrap());
    let submitted = f.submit(&f.a, &f.alice, &saved, selected.clone()).await;
    let repeated = f.submit(&f.b, &f.alice_b, &saved, selected).await;
    assert_eq!(submitted["revision"], repeated["revision"]);
    let machine = f.feedback().await;
    assert_eq!(machine["ready"], true);
    assert_eq!(machine["comments"][0]["body"], "shared but not ready");
    assert_eq!(f.feedback().await, machine);
    assert_eq!(f.read(&f.b, &f.alice_b).await, submitted);
}

#[tokio::test]
async fn readiness_clears_entire_author_selection_not_other_author_and_approval_clears_on_add() {
    let f = ReviewFixture::new().await;
    let (comparison, saved) = f.two_comments().await;
    let selected = selection(saved["review"]["comments"].as_array().unwrap());
    let saved = f.submit(&f.a, &f.alice, &saved, selected).await;
    let approved = f.submit(&f.b, &f.bob, &saved, json!([])).await;
    let id = approved["review"]["comments"][0]["id"].as_str().unwrap();
    let edited = f.json(&f.b, Method::PATCH, &f.comment_path(id), f.alice_b.write(), Some(json!({"generation":saved["review"]["generation"],"content_version":1,"body":"edited selected"}))).await;
    assert!(edited["review"]["reviewers"].get("7").is_none());
    assert!(edited["review"]["reviewers"].get("8").is_some());
    let machine = f.feedback().await;
    assert_eq!(machine["ready"], true);
    assert_eq!(machine["comments"], json!([]));
    assert_eq!(machine["reviewers"].as_array().unwrap().len(), 1);
    let saved = f
        .comment(
            &f.a,
            &f.bob,
            &comparison,
            "new bob feedback cancels approval",
        )
        .await;
    assert!(saved["review"]["reviewers"].get("8").is_none());
    assert_eq!(f.feedback().await["ready"], false);
    let alice_comments = &saved["review"]["comments"].as_array().unwrap()[..2];
    let submitted = f
        .submit(&f.a, &f.alice, &saved, selection(alice_comments))
        .await;
    let id = submitted["review"]["comments"][1]["id"].as_str().unwrap();
    let deleted = f
        .json(
            &f.b,
            Method::DELETE,
            &f.comment_path(id),
            f.alice_b.write(),
            Some(json!({"generation":submitted["review"]["generation"],"content_version":1})),
        )
        .await;
    assert!(deleted["review"]["reviewers"].get("7").is_none());
    assert_eq!(f.feedback().await["ready"], false);
}

#[tokio::test]
async fn replies_completion_never_submit_and_agent_mutations_never_leak_drafts() {
    let f = ReviewFixture::new().await;
    let comparison = f.compare(&f.a, &f.alice).await;
    let saved = f.comment(&f.a, &f.alice, &comparison, "saved draft").await;
    let id = saved["review"]["comments"][0]["id"].as_str().unwrap();
    let generation = saved["review"]["generation"].clone();
    let replied = f
        .json(
            &f.b,
            Method::POST,
            &f.reply_path(id),
            f.bob.write(),
            Some(json!({"generation":generation,"version":1,"body":"browser reply"})),
        )
        .await;
    assert_eq!(f.feedback().await["ready"], false);
    // An agent can't reply to a draft, even when it guesses the id.
    let denied = f
        .agent_call(
            "reply",
            json!({"generation":generation,"comment_id":id,"version":2,"body":"guess draft id"}),
        )
        .await
        .unwrap_err();
    assert!(denied.starts_with("comment_not_submitted"), "{denied}");
    let submitted = f
        .submit(
            &f.a,
            &f.alice,
            &replied,
            selection(replied["review"]["comments"].as_array().unwrap()),
        )
        .await;
    f.comment(&f.b, &f.bob, &comparison, "private-from-machine-draft")
        .await;
    let reply = f
        .agent_call(
            "reply",
            json!({"generation":generation,"comment_id":id,"version":2,"body":"bot reply"}),
        )
        .await
        .unwrap();
    assert_eq!(reply, json!({"ok":true,"version":3}));
    f.agent_call(
        "resolve",
        json!({"generation":generation,"comment_id":id,"version":3,"completed":true}),
    )
    .await
    .unwrap();
    let machine = f.feedback().await;
    assert_eq!(machine["ready"], true);
    assert_eq!(machine["comments"].as_array().unwrap().len(), 1);
    assert_eq!(machine["comments"][0]["completed"], true);
    assert_eq!(machine["comments"][0]["content_version"], 1);
    assert_eq!(machine["comments"][0]["version"], 4);
    assert_eq!(
        machine["comments"][0]["replies"][1]["author"],
        json!({"kind":"machine","principal":crate::review_agent::AGENT_PRINCIPAL})
    );
    assert!(!machine.to_string().contains("private-from-machine-draft"));
    let browser = f.read(&f.b, &f.alice_b).await;
    assert_eq!(browser["review"]["comments"].as_array().unwrap().len(), 2);
    assert_eq!(
        browser["review"]["reviewers"]["7"],
        submitted["review"]["reviewers"]["7"]
    );
    assert_eq!(browser["review"]["comments"][0], machine["comments"][0]);
}
