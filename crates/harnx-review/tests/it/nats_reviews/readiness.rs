// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{selection, submit_body, ReviewFixture};
use axum::http::{Method, StatusCode};
use serde_json::json;

#[tokio::test]
async fn exact_repeat_submit_after_unrelated_revision_advance_is_noop_but_new_selection_requires_reconfirmation(
) {
    let f = ReviewFixture::new().await;
    let (comparison, saved, generation) = f.saved_comment("alice selected").await;
    let selected = selection(saved["review"]["comments"].as_array().unwrap());
    let original_submit = submit_body(&saved, selected.clone());
    f.submit(&f.a, &f.alice, &saved, selected).await;
    let bob_save = f
        .comment(&f.b, &f.bob, &comparison, "bob unsubmitted")
        .await;
    let repeated = f
        .json(
            &f.b,
            Method::POST,
            &f.endpoint("/submit"),
            f.alice_b.write(),
            Some(original_submit),
        )
        .await;
    assert_eq!(repeated, bob_save);
    let machine = f.feedback().await;
    assert_eq!(machine["comments"].as_array().unwrap().len(), 1);
    assert_eq!(machine["comments"][0]["body"], "alice selected");
    let conflict = f.request(&f.a,Method::POST,&f.endpoint("/submit"),f.alice.write(),Some(json!({"generation":generation,"expected_revision":saved["revision"],"selected":[]}))).await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    assert_eq!(f.feedback().await, machine);
}

#[tokio::test]
async fn unselected_text_edit_preserves_selected_readiness_approval_text_edit_clears_approval() {
    let f = ReviewFixture::new().await;
    let (_, saved) = f.two_comments().await;
    let comments = saved["review"]["comments"].as_array().unwrap();
    let selected = selection(&comments[..1]);
    let ready = f.submit(&f.a, &f.alice, &saved, selected).await;
    let generation = &saved["review"]["generation"];
    let id = comments[1]["id"].as_str().unwrap();
    let edited = f
        .json(
            &f.b,
            Method::PATCH,
            &f.comment_path(id),
            f.alice_b.write(),
            Some(json!({"generation":generation,"content_version":1,"body":"unselected edit"})),
        )
        .await;
    assert_eq!(edited["review"]["reviewers"], ready["review"]["reviewers"]);
    assert_eq!(f.feedback().await["comments"], json!([comments[0]]));
    let approved = f.submit(&f.a, &f.alice, &edited, json!([])).await;
    assert_eq!(f.feedback().await["ready"], true);
    let edited = f.json(&f.b,Method::PATCH,&f.comment_path(id),f.alice_b.write(),Some(json!({"generation":generation,"content_version":2,"body":"text changed after approval"}))).await;
    assert!(edited["review"]["reviewers"].get("7").is_none());
    assert_ne!(approved["revision"], edited["revision"]);
    assert_eq!(f.feedback().await["ready"], false);
}
