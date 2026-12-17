// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{machine_headers, selection, ReviewFixture};
use axum::http::Method;
use serde_json::{json, Value};

fn thread_path(f: &ReviewFixture, comment_id: &str, action: &str) -> String {
    format!("{}/comments/{comment_id}/{action}", f.machine_path())
}

/// Machine reply and completion body for the first submitted comment of `machine`.
fn thread_body(machine: &Value, extra: Value) -> (String, Value) {
    let comment = &machine["comments"][0];
    let mut body = json!({"generation": machine["generation"], "version": comment["version"]});
    body.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    (comment["id"].as_str().unwrap().to_owned(), body)
}

#[tokio::test]
async fn machine_reads_replies_and_completion_cross_replicas_with_submitted_feedback_only() {
    let f = ReviewFixture::new().await;
    let missing = f.machine().await;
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
    let feedback = f.machine().await;
    assert_eq!(feedback["comments"].as_array().unwrap().len(), 1);
    assert_eq!(feedback["comments"][0]["body"], "submitted human feedback");
    // Reads don't consume feedback.
    assert_eq!(f.machine().await, feedback);

    let (id, reply) = thread_body(&feedback, json!({"body": "bot handled feedback"}));
    let replied = f
        .json(
            &f.b,
            Method::POST,
            &thread_path(&f, &id, "replies"),
            machine_headers(),
            Some(reply),
        )
        .await;
    assert_eq!(replied, json!({"ok": true}));
    let (id, complete) = thread_body(&f.machine().await, json!({"completed": true}));
    let completed = f
        .json(
            &f.a,
            Method::PUT,
            &thread_path(&f, &id, "completed"),
            machine_headers(),
            Some(complete),
        )
        .await;
    assert_eq!(completed, json!({"ok": true}));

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
    let approval = f.machine().await;
    assert_eq!(approval["ready"], true);
    assert_eq!(approval["comments"], json!([]));
    assert_eq!(approval["reviewers"].as_array().unwrap().len(), 1);
    assert_eq!(approval["reviewers"][0]["author"]["github_user_id"], 8);
}
