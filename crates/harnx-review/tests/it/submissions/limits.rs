// SPDX-License-Identifier: MIT OR Apache-2.0

//! The largest submit that must work, and the ones that are too large.

use super::desk::{on_both_shelves, outcome, Tab};
use axum::http::Method;
use serde_json::json;

const TOO_LARGE: (u16, &str) = (413, "resource_limit");
const MESSAGE_BYTES: usize = 16 * 1024;

/// Saves comments of 16 KiB until the review has no room for another.
async fn fill(tab: &Tab<'_>) {
    let text = "x".repeat(MESSAGE_BYTES);
    for _ in 0..40 {
        let before = tab.stored().await;
        let request = tab.comment_request(&text);
        let (status, answer) = tab
            .sending(Method::POST, ("/comments", None), request)
            .await;
        if status == 200 {
            continue;
        }
        assert_eq!(
            (status, answer["error"].as_str().unwrap()),
            TOO_LARGE,
            "{answer}"
        );
        let message = answer["message"].as_str().unwrap();
        assert!(
            message.contains("512 KiB") && message.contains("nothing was saved"),
            "{message}"
        );
        assert_eq!(tab.stored().await, before);
        return;
    }
    panic!("the review never filled up");
}

/// Each character of the message takes six bytes in the request.
#[tokio::test]
async fn the_largest_valid_submit_is_accepted() {
    on_both_shelves(async |desk| {
        let subject = desk.plan_review().await;
        let alice = desk.tab(&desk.alice, &subject);
        let id = alice.comment("text").await;
        alice.reply(&id, "a reply").await;
        desk.copy_comment(300).await;
        let message = "\u{1}".repeat(MESSAGE_BYTES);
        let request = alice.submit_request("request_changes", &message).await;
        assert_eq!(
            request["expected"]["threads"].as_array().unwrap().len(),
            300
        );
        assert!(request.to_string().len() > 128 * 1024);
        let (status, answer) = alice.submitting("k", &request).await;
        assert_eq!((status, outcome(&answer)), (200, ("submitted", false, 1)));
        assert_eq!(answer["submission"]["threads"], 300);
        assert_eq!(answer["submission"]["message"], message);
    })
    .await;
}

#[tokio::test]
async fn an_oversized_message_is_refused() {
    on_both_shelves(async |desk| {
        let subject = desk.commit_review(&desk.alice).await;
        let alice = desk.tab(&desk.alice, &subject);
        alice.comment("text").await;
        let message = "x".repeat(MESSAGE_BYTES + 1);
        let request = alice.submit_request("comment", &message).await;
        let message = alice.refused("k", &request, TOO_LARGE).await;
        assert!(message.contains("16 KiB"), "{message}");

        // Past what the route reads at all.
        let mut request = request;
        request["message"] = json!("x".repeat(256 * 1024));
        let before = alice.stored().await;
        let (status, answer) = alice.submitting("k", &request).await;
        assert_eq!(
            (status, answer["error"].as_str().unwrap()),
            TOO_LARGE,
            "{answer}"
        );
        let message = answer["message"].as_str().unwrap();
        assert!(message.contains("256 KiB"), "{message}");
        assert_eq!(alice.stored().await, before);
    })
    .await;
}

#[tokio::test]
async fn a_full_review_refuses_comments_and_submits_that_dont_fit() {
    on_both_shelves(async |desk| {
        let subject = desk.commit_review(&desk.alice).await;
        let alice = desk.tab(&desk.alice, &subject);
        fill(&alice).await;
        let message = "x".repeat(MESSAGE_BYTES);
        let request = alice.submit_request("comment", &message).await;
        let message = alice.refused("k", &request, TOO_LARGE).await;
        assert!(message.contains("512 KiB"), "{message}");
        // Deleting a comment makes room, and the key is still free.
        let first = alice.review().await["comments"][0]["id"].clone();
        alice.delete(first.as_str().unwrap()).await;
        assert_eq!(
            outcome(&alice.submit("k", "comment", "").await),
            ("submitted", false, 1)
        );
    })
    .await;
}

/// The store refuses a record within a few bytes of its limit. Before the check allowed for that, such
/// a write was resent for 15 seconds and then answered as an outage.
#[tokio::test]
async fn a_write_that_ends_just_under_the_limit_is_too_large() {
    on_both_shelves(async |desk| {
        let subject = desk.commit_review(&desk.alice).await;
        let alice = desk.tab(&desk.alice, &subject);
        let id = alice.comment("text").await;
        desk.copy_comment(2).await;
        // Set `agent_version` before padding so later edits don't add its bytes.
        alice.edit(&id, "prepared").await;
        // Both ends are tested, with room for timestamps that are a few digits longer or shorter.
        let limit = 512 * 1024;
        desk.pad_review(limit - 1000).await;
        for (left, status) in [(110, 413), (160, 200)] {
            let before = alice.stored().await;
            let more = 1000 - left;
            let request = json!({
                "content_version": alice.thread(&id).await["content_version"],
                "body": format!("text{}", "x".repeat(more)),
            });
            let path = format!("/comments/{id}");
            let answer = alice.sending(Method::PATCH, (&path, None), request).await;
            assert_eq!(answer.0, status, "{}", answer.1["message"]);
            let after = alice.stored().await;
            if status == 413 {
                assert_eq!(answer.1["error"], "resource_limit");
                assert_eq!(after, before);
            } else {
                let size = after[1].to_string().len();
                assert!((limit - 200..=limit - 128).contains(&size), "{size}");
            }
        }
    })
    .await;
}

/// A record written before updates left that room still loads, and a delete still works on it.
#[tokio::test]
async fn a_record_at_the_limit_still_loads_and_can_shrink() {
    on_both_shelves(async |desk| {
        let subject = desk.commit_review(&desk.alice).await;
        let alice = desk.tab(&desk.alice, &subject);
        let id = alice.comment("text").await;
        desk.copy_comment(2).await;
        desk.pad_review(512 * 1024).await;
        let left = alice.delete(&id).await;
        assert_eq!(left["review"]["comments"].as_array().unwrap().len(), 1);
    })
    .await;
}

/// Only submits may be larger than 128 KiB.
#[tokio::test]
async fn other_routes_keep_the_smaller_request_limit() {
    on_both_shelves(async |desk| {
        for subject in [
            desk.plan_review().await,
            desk.commit_review(&desk.alice).await,
        ] {
            let alice = desk.tab(&desk.alice, &subject);
            let id = alice.comment("text").await;
            let comment = format!("/comments/{id}");
            let replies = format!("{comment}/replies");
            let completed = format!("{comment}/completed");
            for (method, path) in [
                (Method::POST, "/comments"),
                (Method::PATCH, &comment),
                (Method::DELETE, &comment),
                (Method::POST, &replies),
                (Method::PUT, &completed),
                (Method::POST, "/submit"),
            ] {
                // With a larger limit, the unknown field would be refused instead of the size.
                let request = json!({"padding": "x".repeat(130 * 1024)});
                let (status, answer) = alice.sending(method, (path, None), request).await;
                assert_eq!(status, 413, "{path}: {answer}");
            }
        }
    })
    .await;
}
