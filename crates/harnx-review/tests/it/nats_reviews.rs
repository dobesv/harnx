// SPDX-License-Identifier: MIT OR Apache-2.0

mod anchors;
mod boundaries;
mod events;
pub(crate) mod fixture;
mod idempotency;
mod machine_feedback;
mod machine_replies;
mod metrics;
mod open;
mod preparing;
mod provenance;
mod races;
mod readiness;
mod scopes;
mod storage;
mod threads;
mod throttle;
mod viewed;

use axum::http::{Method, StatusCode};
use fixture::{machine_headers, selection, submit_body, ReviewFixture};
use serde_json::json;

#[tokio::test]
async fn two_replicas_first_open_shared_saves_and_submitted_only_machine_state() {
    let f = ReviewFixture::new().await;
    let missing = f.machine().await;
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
    assert_eq!(f.machine().await["comments"], json!([]));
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
    let machine = f.machine().await;
    assert_eq!(machine["ready"], true);
    assert_eq!(machine["comments"][0]["body"], "shared but not ready");
    assert_eq!(f.machine().await, machine);
    assert_eq!(f.read(&f.b, &f.alice_b).await, submitted);
    let url = f
        .json(
            &f.b,
            Method::POST,
            "/review/api/machine/url",
            machine_headers(),
            Some(
                json!({"repo":{"owner":"owner","name":"repo"},"base":"main","head":"feature/name"}),
            ),
        )
        .await;
    assert_eq!(url["head_sha"], f.auth.git.feature);
    assert!(url["url"]
        .as_str()
        .unwrap()
        .contains("/review/owner/repo/compare/"));
    assert!(url["url"]
        .as_str()
        .unwrap()
        .contains("head_label=feature%2Fname"));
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
    let machine = f.machine().await;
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
    assert_eq!(f.machine().await["ready"], false);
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
    assert_eq!(f.machine().await["ready"], false);
}

#[tokio::test]
async fn replies_completion_never_submit_and_machine_mutations_never_leak_drafts() {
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
    assert_eq!(f.machine().await["ready"], false);
    let denied = f
        .request(
            &f.a,
            Method::POST,
            &format!("{}/comments/{id}/replies", f.machine_path()),
            machine_headers(),
            Some(json!({"generation":generation,"version":2,"body":"guess draft id"})),
        )
        .await;
    assert_eq!(denied.status(), StatusCode::NOT_FOUND);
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
        .json(
            &f.b,
            Method::POST,
            &format!("{}/comments/{id}/replies", f.machine_path()),
            machine_headers(),
            Some(json!({"generation":generation,"version":2,"body":"bot reply"})),
        )
        .await;
    assert_eq!(reply, json!({"ok":true}));
    f.json(
        &f.a,
        Method::PUT,
        &format!("{}/comments/{id}/completed", f.machine_path()),
        machine_headers(),
        Some(json!({"generation":generation,"version":3,"completed":true})),
    )
    .await;
    let machine = f.machine().await;
    assert_eq!(machine["ready"], true);
    assert_eq!(machine["comments"].as_array().unwrap().len(), 1);
    assert_eq!(machine["comments"][0]["completed"], true);
    assert_eq!(machine["comments"][0]["content_version"], 1);
    assert_eq!(machine["comments"][0]["version"], 4);
    assert_eq!(
        machine["comments"][0]["replies"][1]["author"],
        json!({"kind":"machine","principal":"review-bot"})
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
