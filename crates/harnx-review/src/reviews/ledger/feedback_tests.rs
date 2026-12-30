// SPDX-License-Identifier: MIT OR Apache-2.0

//! What `reviews_feedback` returns for a review with a ledger.

use super::tests::{agent, ledger, reply, review, reviewer, submission, thread};
use crate::{
    delivery::feedback_text,
    model::ReviewTarget,
    reviews::{
        feedback::{
            feedback_revision, read_feedback, test_plans::TestPlans, FeedbackQuery, PAGE_BYTES,
        },
        model::ReviewVersion,
    },
};
use serde_json::{json, Value};

fn version(threads: Vec<Value>, submissions: Value) -> ReviewVersion {
    let mut review = review(
        threads,
        ledger(submissions, json!([{"id": "gone", "last_sent": 1}])),
    );
    review.target = ReviewTarget::Plan {
        plan_url: "cid:plan:pantheon%2Fatlas/abcDEF/plan".into(),
    };
    ReviewVersion {
        revision: 9,
        review,
    }
}

fn approval(number: u64, user: u64, plan_version: Option<String>) -> Value {
    let mut approval = submission(number, user, "approve");
    if let Some(plan_version) = plan_version {
        approval["plan_version"] = json!(plan_version);
    }
    approval
}

async fn read(plans: &TestPlans, version: &ReviewVersion, query: FeedbackQuery) -> Value {
    read_feedback(plans, &version.review.target, version, &query)
        .await
        .unwrap()
}

#[tokio::test]
async fn feedback_shows_the_history_and_where_each_message_was_sent() {
    let sent = |first, last| json!({"content_version": 2, "first": first, "last": last});
    let replies = json!([
        reply("r1", reviewer(6), Some(2)),
        reply("r2", agent(), None)
    ]);
    let threads = vec![
        thread(
            "open",
            json!({"sent": sent(1, 3), "reopened_in": 3, "replies": replies}),
        ),
        thread("done", json!({"sent": sent(1, 1), "completed": true})),
        // Its author sent nothing here, so it isn't one of that reviewer's open comments.
        thread(
            "draft",
            json!({"replies": [reply("r3", reviewer(6), Some(2))], "unsubmitted_by": ["user5"]}),
        ),
        thread("unseen", json!({})),
    ];
    let mut changes = submission(1, 5, "request_changes");
    changes["message"] = json!("start over");
    changes["submitted_at"] = json!("2026-12-11T00:00:00Z");
    changes["key"] = json!("k");
    changes["request"] = json!("r");
    let submissions = json!([
        changes,
        submission(2, 6, "comment"),
        submission(3, 5, "comment")
    ]);
    let version = version(threads, submissions);
    // Nobody approved, so the plan doesn't matter.
    let read = read(&TestPlans::Forbidden, &version, FeedbackQuery::default()).await;
    let row = |number, user, verdict, message, submitted_at: Value| {
        json!({"number": number, "author": reviewer(user), "verdict": verdict,
               "message": message, "threads": 1, "submitted_at": submitted_at})
    };
    assert_eq!(
        read["submissions"],
        json!([
            row(
                1,
                5,
                "request_changes",
                json!("start over"),
                json!("2026-12-11T00:00:00Z")
            ),
            row(2, 6, "comment", json!(null), json!(null)),
            row(3, 5, "comment", json!(null), json!(null)),
        ])
    );
    assert_eq!(
        read["reviewers"],
        json!([
            {"author": reviewer(5), "verdict": "request_changes", "submission": 1, "open_threads": 1},
            {"author": reviewer(6), "verdict": "comment", "submission": 2, "open_threads": 0},
        ])
    );
    let comments = read["comments"].as_array().unwrap();
    let state = |n: usize| {
        let comment = &comments[n];
        let names = ["id", "body", "body_sent", "reopened_in", "unsubmitted_by"];
        json!(names.map(|name| comment.get(name).unwrap()))
    };
    assert_eq!(comments.len(), 3);
    assert_eq!(
        json!([state(0), state(1), state(2)]),
        json!([
            ["open", "body of open", {"first": 1, "last": 3}, 3, []],
            ["done", "body of done", {"first": 1, "last": 1}, null, []],
            ["draft", null, null, null, ["user5"]],
        ])
    );
    let replies = &comments[0]["replies"];
    assert_eq!(replies[0]["submission"], 2);
    assert_eq!(replies[1].get("submission"), None);
}

#[tokio::test]
async fn approvals_come_with_the_plan_version_to_compare_them_with() {
    let current = TestPlans::version_of("now");
    let submissions = json!([
        approval(1, 5, Some(current.clone())),
        approval(1, 6, Some("v1-nats-earlier".into())),
        approval(1, 7, None),
    ]);
    let version = version(vec![], submissions);
    let answer = read(&TestPlans::Holding("now"), &version, Default::default()).await;
    assert_eq!(answer["current_plan_version"], json!(current));
    let versions = |answer: &Value| {
        let reviewers = answer["reviewers"].as_array().unwrap().iter();
        let versions = reviewers.map(|reviewer| reviewer.get("plan_version").cloned());
        versions.collect::<Vec<_>>()
    };
    let expected = [Some(json!(current)), Some(json!("v1-nats-earlier")), None];
    assert_eq!(versions(&answer), expected);
    let note = answer["approval_note"].as_str().unwrap();
    assert!(note.contains("Approved an earlier version"), "{note}");

    let unreadable = read(&TestPlans::Failing, &version, Default::default()).await;
    assert_eq!(unreadable["current_plan_version"], json!(null));
    assert_eq!(versions(&unreadable), expected);
}

#[tokio::test(start_paused = true)]
async fn a_plan_store_that_never_answers_doesnt_hold_up_the_feedback() {
    let version = version(vec![], json!([approval(1, 5, None)]));
    let answer = read(&TestPlans::Hanging, &version, Default::default()).await;
    assert_eq!(answer["current_plan_version"], json!(null));
}

#[tokio::test]
async fn the_plan_is_read_only_for_a_standing_approval_of_a_plan() {
    let changed_mind = json!([approval(1, 5, None), submission(2, 5, "request_changes")]);
    let mut commit = version(vec![], json!([approval(1, 5, None)]));
    commit.review.target = ReviewTarget::Commit {
        repo_id: 42,
        head_sha: "a".repeat(40),
    };
    for version in [
        version(vec![], json!([])),
        version(vec![], changed_mind),
        commit,
    ] {
        let answer = read(&TestPlans::Forbidden, &version, Default::default()).await;
        assert_eq!(answer.get("approval_note"), None);
        assert_eq!(answer.get("current_plan_version"), None);
    }
    let approved = version(vec![], json!([approval(1, 5, None)]));
    let stale = FeedbackQuery {
        revision: Some(1),
        ..Default::default()
    };
    let target = &approved.review.target;
    let refused = read_feedback(&TestPlans::Forbidden, target, &approved, &stale).await;
    assert_eq!(refused.unwrap_err().code, "feedback_changed");
}

/// Everything that varies is as long as it gets, and every byte of the text needs escaping.
#[tokio::test]
async fn pages_with_the_plan_version_stay_within_the_limit() {
    let sent = json!({"content_version": 2, "first": 1, "last": 1});
    let body = "\u{0001}".repeat(10_000);
    let threads = vec![thread("long", json!({"sent": sent, "body": body}))];
    let version = version(threads, json!([approval(1, 5, None)]));
    let plans = [
        TestPlans::Holding("one"),
        TestPlans::Holding("another"),
        TestPlans::Failing,
    ];
    let mut query = FeedbackQuery::default();
    let mut joined = String::new();
    let mut versions = Vec::new();
    for plans in plans.iter().cycle() {
        let page = read(plans, &version, query).await;
        assert!(page.to_string().len() <= PAGE_BYTES);
        joined.push_str(page["text"].as_str().unwrap());
        versions.push(page["current_plan_version"].clone());
        query = FeedbackQuery {
            generation: Some("g".into()),
            revision: page["revision"].as_u64(),
            byte_offset: page["next_byte_offset"].as_u64().map(|next| next as usize),
            ..Default::default()
        };
        if query.byte_offset.is_none() {
            break;
        }
    }
    assert!(
        versions.len() > 2 && versions[0] != versions[1],
        "{versions:?}"
    );
    let whole: Value = serde_json::from_str(&joined).unwrap();
    assert_eq!(whole["comments"][0]["body"], json!(body));
    assert_eq!(whole.get("current_plan_version"), None);
}

#[tokio::test]
async fn asking_for_a_deleted_comment_tells_only_about_sent_ones() {
    let version = version(vec![thread("draft", json!({}))], json!([]));
    let mut answers = Vec::new();
    for id in ["gone", "draft", "unknown"] {
        let query = FeedbackQuery {
            comment_id: Some(id.into()),
            ..Default::default()
        };
        let target = &version.review.target;
        let refused = read_feedback(&TestPlans::Forbidden, target, &version, &query).await;
        let error = refused.unwrap_err();
        answers.push((error.status.as_u16(), error.code, error.message));
    }
    assert_eq!((answers[0].0, answers[0].1), (404, "comment_deleted"));
    assert_eq!((answers[1].0, answers[1].1), (404, "comment_not_submitted"));
    assert_eq!(answers[1], answers[2]);
}

/// Prompts move the URLs to the server's own base. The tool reads them as stored.
#[tokio::test]
async fn the_arguments_in_a_prompt_are_accepted_when_the_url_was_moved() {
    let sent = json!({"content_version": 2, "first": 1, "last": 1});
    let version = version(
        vec![thread("c", json!({"sent": sent}))],
        json!([submission(1, 5, "comment")]),
    );
    let base = "https://elsewhere.example/review/".parse().unwrap();
    let text = feedback_text(&version, &base, None).await.unwrap();
    let args = text.split("with reviews_feedback ").nth(1).unwrap();
    let args = serde_json::Deserializer::from_str(args).into_iter::<Value>();
    let mut args = args.take(1).next().unwrap().unwrap();
    args.as_object_mut().unwrap().remove("plan_url").unwrap();
    let revision = args["revision"].as_u64().unwrap();
    assert!(
        text.contains(&format!("\nrevision: {revision}\n")),
        "{text}"
    );
    let query = serde_json::from_value(args).unwrap();
    let page = read(&TestPlans::Forbidden, &version, query).await;
    assert_eq!(page["next_byte_offset"], json!(null));
}

/// The plan fields can be what takes a small result over the limit.
#[tokio::test]
async fn a_result_that_fits_only_without_the_plan_fields_is_paged() {
    let plans = TestPlans::Holding("the plan");
    let with_body = |length: usize| {
        let sent = json!({"content_version": 2, "first": 1, "last": 1});
        let threads = vec![thread(
            "c",
            json!({"sent": sent, "body": "x".repeat(length)}),
        )];
        version(threads, json!([approval(1, 5, None)]))
    };
    let small = read(&plans, &with_body(1), Default::default()).await;
    assert_eq!(small.get("format"), None);
    let mut text = small.clone();
    for field in ["current_plan_version", "approval_note"] {
        text.as_object_mut().unwrap().remove(field).unwrap();
    }
    // Room for a revision with more digits.
    let long = with_body(PAGE_BYTES - text.to_string().len() - 20);
    let page = read(&plans, &long, Default::default()).await;
    assert_eq!(page["format"], "submitted_review_json");
    assert!(page["total_bytes"].as_u64().unwrap() <= PAGE_BYTES as u64);
    assert!(page.to_string().len() <= PAGE_BYTES);
    assert_eq!(page["current_plan_version"], small["current_plan_version"]);
}

#[tokio::test]
async fn an_offset_that_starts_no_page_is_refused_before_the_plan_is_read() {
    let version = version(vec![], json!([approval(1, 5, None)]));
    let query = FeedbackQuery {
        generation: Some("g".into()),
        revision: Some(feedback_revision(&version).unwrap()),
        byte_offset: Some(usize::MAX),
        ..Default::default()
    };
    let target = &version.review.target;
    let refused = read_feedback(&TestPlans::Forbidden, target, &version, &query).await;
    assert_eq!(refused.unwrap_err().code, "invalid_request");
}
