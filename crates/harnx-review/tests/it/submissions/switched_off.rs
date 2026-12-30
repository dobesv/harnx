// SPDX-License-Identifier: MIT OR Apache-2.0

//! With the switch off, new reviews have no ledger and a review that has one keeps it. With it on,
//! stored reviews without one are upgraded when they're read.

use super::desk::{on_both_shelves, outcome};
use axum::http::Method;
use harnx_review::reviews::SubmissionReviews;
use serde_json::json;

const MISSING: (u16, &str) = (404, "not_found");

#[tokio::test]
async fn an_older_review_has_no_submissions_and_isnt_touched() {
    on_both_shelves(async |desk| {
        let desk = desk.reopened(SubmissionReviews::default()).await;
        for subject in [
            desk.plan_review().await,
            desk.commit_review(&desk.alice).await,
        ] {
            let alice = desk.tab(&desk.alice, &subject);
            alice.comment("text").await;
            let expected = json!({"last_submission": null, "threads": []});
            for (verdict, message) in [("comment", "m"), ("approve", "")] {
                let request = json!({"verdict": verdict, "message": message, "expected": expected});
                alice.refused("k", &request, MISSING).await;
            }
            // It isn't the request's fault, so that isn't what the answer is about.
            let request = |message: String| {
                json!({"verdict": "comment", "message": message, "expected": expected})
            };
            let too_long = request("x".repeat(16 * 1024 + 1));
            alice.refused("k", &too_long, MISSING).await;
            let before = alice.stored().await;
            let keyless = ("/submissions", None);
            let (status, answer) = alice
                .sending(Method::POST, keyless, request("m".into()))
                .await;
            assert_eq!((status, answer["error"].as_str().unwrap()), MISSING);
            assert_eq!(alice.stored().await, before);
            let review = alice.review().await;
            for field in ["submissions", "standing"] {
                assert_eq!(review.get(field), None);
            }
            assert_eq!(review["comments"][0].get("sent"), None);
        }
    })
    .await;
}

#[tokio::test]
async fn a_review_that_takes_submissions_keeps_working_with_the_switch_off() {
    on_both_shelves(async |desk| {
        let plan = desk.plan_review().await;
        let commit = desk.commit_review(&desk.alice).await;
        let off = desk.reopened(SubmissionReviews::default()).await;
        for subject in [&plan, &commit] {
            let before = desk.tab(&desk.alice, subject);
            let id = before.comment("text").await;
            before.submit("on", "request_changes", "").await;

            let after = off.tab(&off.alice, subject);
            assert_eq!(after.review().await["submissions"][0]["number"], 1);
            after.edit(&id, "edited").await;
            after.reply(&id, "and a reply").await;
            let answer = after.submit("off", "approve", "").await;
            assert_eq!(outcome(&answer), ("submitted", false, 2));
            assert_eq!(before.thread(&id).await["unsent"], json!([]));
        }
    })
    .await;
}
