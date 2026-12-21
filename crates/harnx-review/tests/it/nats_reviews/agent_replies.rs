// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{selection, ReviewFixture};
use axum::http::Method;
use serde_json::{json, Value};

/// Thread arguments for the first submitted comment of `feedback`, plus `extra`.
fn thread_args(feedback: &Value, extra: Value) -> Value {
    let comment = &feedback["comments"][0];
    let mut args = json!({
        "generation": feedback["generation"],
        "comment_id": comment["id"],
        "version": comment["version"],
    });
    args.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    args
}

#[tokio::test]
async fn agent_reads_replies_and_completion_cross_replicas_with_submitted_feedback_only() {
    let f = ReviewFixture::new().await;
    let missing = f.feedback().await;
    assert_eq!(missing["review_exists"], false);
    assert_eq!(missing["ready"], false);

    let comparison = f.compare(&f.a, &f.alice).await;
    f.comment(&f.a, &f.alice, &comparison, "submitted human feedback")
        .await;
    f.comment(&f.b, &f.bob, &comparison, "not yet submitted")
        .await;
    let shared = f.read(&f.b, &f.alice_b).await;
    f.submit(
        &f.b,
        &f.alice_b,
        &shared,
        selection(&shared["review"]["comments"].as_array().unwrap()[..1]),
    )
    .await;
    let feedback = f.feedback().await;
    assert_eq!(feedback["comments"].as_array().unwrap().len(), 1);
    assert_eq!(feedback["comments"][0]["body"], "submitted human feedback");
    // Reads don't consume feedback.
    assert_eq!(f.feedback().await, feedback);

    let replied = f
        .agent_call(
            "reply",
            thread_args(&feedback, json!({"body": "bot handled feedback"})),
        )
        .await
        .unwrap();
    assert_eq!(replied["ok"], true);
    let completed = f
        .agent_call(
            "resolve",
            thread_args(&f.feedback().await, json!({"completed": true})),
        )
        .await
        .unwrap();
    assert_eq!(completed["ok"], true);

    let browser_a = f.read(&f.a, &f.alice).await;
    let browser_b = f.read(&f.b, &f.alice_b).await;
    assert_eq!(browser_a, browser_b);
    assert_eq!(browser_a["review"]["comments"][0]["completed"], true);
    assert_eq!(
        browser_a["review"]["comments"][0]["replies"][0]["body"],
        "bot handled feedback"
    );

    let id = browser_a["review"]["comments"][0]["id"].as_str().unwrap();
    let edited = f.json(&f.a, Method::PATCH, &f.comment_path(id), f.alice.write(), Some(json!({"generation":feedback["generation"],"content_version":1,"body":"edited clears readiness"}))).await;
    f.submit(&f.b, &f.bob, &edited, json!([])).await;
    let approval = f.feedback().await;
    assert_eq!(approval["ready"], true);
    assert_eq!(approval["comments"], json!([]));
    assert_eq!(approval["reviewers"].as_array().unwrap().len(), 1);
    assert_eq!(approval["reviewers"][0]["author"]["github_user_id"], 8);
}
