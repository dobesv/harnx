// SPDX-License-Identifier: MIT OR Apache-2.0

//! Every response that has a review in it, on a review in which each stored field is set.

use super::desk::{on_both_shelves, Desk, Subject, Tab};
use axum::http::Method;
use serde_json::{json, Value};

/// Stored in a review, a comment, a reply or a submission, and never sent to browsers.
const STORED_ONLY: [&str; 14] = [
    "access_token",
    "agent_version",
    "completed_by",
    "deleted",
    "first",
    "idempotency",
    "key",
    "ledger",
    "reopened_by",
    "reopened_in",
    "request",
    "submits",
    "unsubmitted_by",
    "v",
];

fn names(value: &Value) -> Vec<&str> {
    value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect()
}

fn assert_no_stored_names(value: &Value) {
    match value {
        Value::Object(fields) => {
            for (name, value) in fields {
                assert!(!STORED_ONLY.contains(&name.as_str()), "{name}");
                assert_no_stored_names(value);
            }
        }
        Value::Array(values) => values.iter().for_each(assert_no_stored_names),
        _ => {}
    }
}

/// `version` is `{revision, review}`.
fn assert_public(from: &str, version: &Value) {
    println!("{from}");
    assert!(version["revision"].is_u64(), "{version}");
    let review = &version["review"];
    assert_no_stored_names(review);
    assert_eq!(review["reviewers"], json!({}));
    assert!(review["submissions"].is_array() && review["standing"].is_array());
    for submission in review["submissions"].as_array().unwrap() {
        let expected = [
            "author",
            "message",
            "number",
            "submitted_at",
            "threads",
            "verdict",
        ];
        let mut fields = names(submission);
        fields.sort_unstable();
        assert_eq!(fields, expected);
    }
    for comment in review["comments"].as_array().unwrap() {
        assert!(comment["sent"].is_boolean() && comment["original_sent"].is_boolean());
        assert!(comment["unsent"].is_array(), "{comment}");
        for reply in comment["replies"].as_array().unwrap() {
            let mut fields = names(reply);
            fields.sort_unstable();
            assert_eq!(fields, ["author", "body", "created_at", "id"]);
        }
    }
}

/// Leaves a review with an edited, replied to, completed and reopened thread, a thread that was
/// sent and then deleted, and submissions by two reviewers. Returns the thread's id.
async fn busy_thread(desk: &Desk, subject: &Subject) -> String {
    let alice = desk.tab(&desk.alice, subject);
    let bob = desk.tab(&desk.bob, subject);
    let id = alice.comment("busy").await;
    let gone = alice.comment("gone").await;
    alice.submit("a1", "comment", "first").await;
    alice.delete(&gone).await;
    alice.complete(&id, true).await;
    bob.complete(&id, false).await;
    bob.submit("b1", "request_changes", "").await;
    bob.reply(&id, "unsent reply").await;
    alice.reply(&id, "sent reply").await;
    alice.submit("a2", "comment", "").await;
    alice.complete(&id, true).await;
    bob.complete(&id, false).await;
    alice.edit(&id, "edited").await;
    let stored = alice.stored().await;
    let [record, comment] = [&stored[1], &stored[1]["comments"][0]];
    for (value, fields) in [
        (record, &["ledger", "submits"][..]),
        (
            comment,
            &[
                "agent_version",
                "completed_by",
                "reopened_by",
                "reopened_in",
                "sent",
                "unsubmitted_by",
            ],
        ),
        (&record["ledger"], &["deleted", "submissions"]),
    ] {
        for field in fields {
            assert!(!value[field].is_null(), "{field}: {value}");
        }
    }
    id
}

async fn send(tab: &Tab<'_>, method: Method, suffix: &str, data: Value) -> Value {
    let (status, answer) = tab.sending(method, (suffix, Some("responses")), data).await;
    assert_eq!(status, 200, "{suffix}: {answer}");
    answer
}

/// Every change to a review that both route trees have, and the replays of those that replay.
async fn assert_changes_answer_publicly(tab: &Tab<'_>, id: &str) {
    let comment = tab.comment_request("new");
    let reply = tab.reply_request(id, "new").await;
    let replies = format!("/comments/{id}/replies");
    for (from, extra) in [("first", false), ("replay", true)] {
        let created = send(tab, Method::POST, "/comments", comment.clone()).await;
        assert_public(&format!("comment, {from}"), &created);
        assert_eq!(created["replayed"], extra);
        let replied = send(tab, Method::POST, &replies, reply.clone()).await;
        assert_public(&format!("reply, {from}"), &replied);
        assert_eq!(replied["replayed"], extra);
    }
    assert_public("edit", &tab.edit(id, "edited again").await);
    let request = tab.submit_request("approve", "").await;
    for from in ["submit", "submit, replay"] {
        assert_public(from, &tab.submitting("s", &request).await.1);
    }
    let approved = tab.submit("s2", "approve", "").await;
    assert_eq!(approved["outcome"], "already_approved");
    assert_public("already approved", &approved);
    assert_public("complete", &tab.complete(id, true).await);
    assert_public("reopen", &tab.complete(id, false).await);
    assert_public("delete", &tab.delete(id).await);
}

#[tokio::test]
async fn commit_review_responses_have_the_send_state_and_nothing_stored_only() {
    on_both_shelves(async |desk| {
        let subject = desk.commit_review(&desk.alice).await;
        let id = busy_thread(desk, &subject).await;
        let alice = desk.tab(&desk.alice, &subject);
        assert_public("compare", &desk.compare(&desk.alice).await["review"]);
        assert_public("get", &alice.load().await);
        let snapshot = subject.place["locator"]["snapshot"].clone();
        assert_public("open", &desk.open_snapshot(&desk.alice, snapshot).await);
        let generation = subject.place["generation"].as_str().unwrap();
        let viewed = format!("/viewed?generation={generation}");
        let viewed = send(&alice, Method::GET, &viewed, json!({})).await;
        assert_public("viewed", &viewed["review"]);
        assert_changes_answer_publicly(&alice, &id).await;
    })
    .await;
}

#[tokio::test]
async fn plan_review_responses_have_the_send_state_and_nothing_stored_only() {
    on_both_shelves(async |desk| {
        let subject = desk.plan_review().await;
        let id = busy_thread(desk, &subject).await;
        let alice = desk.tab(&desk.alice, &subject);
        assert_public("get", &alice.load().await["review"]);
        assert_changes_answer_publicly(&alice, &id).await;
    })
    .await;
}
