// SPDX-License-Identifier: MIT OR Apache-2.0

//! No text an agent gets may contain what a reviewer hasn't submitted. [`agent_texts`] lists every
//! such text that is made from a stored review; add new ones there.

use super::{
    range::SubmissionRange,
    tests::{agent, ledger, reply, review, reviewer, submission, thread},
    ReviewLedger,
};
use crate::{
    delivery::{feedback_text, submissions_text, DRAFT_BODY},
    model::ReviewTarget,
    reviews::{
        agent_view::agent_view,
        feedback::{feedback_revision, read_feedback, test_plans::TestPlans, FeedbackQuery},
        model::ReviewVersion,
        projection::submitted_projection,
    },
};
use serde_json::{json, Value};

/// In every unsent message, and nowhere else.
const UNSENT: &str = "UNSENT";
/// What reviewers and agents sent, in the order of the threads. Prompts leave out the replies.
const SENT_BODIES: [&str; 2] = ["comment sent by 5", "comment sent by 6"];
const SENT: [&str; 7] = [
    "comment sent by 5",
    "reply sent by 6",
    "agent answer to 5",
    "comment sent by 6",
    "reply sent by 5",
    "agent answer to 6",
    "reply sent to a draft",
];
/// A submission's message. It comes before the threads.
const MESSAGE: &str = "message sent by 6";
const PLANS: TestPlans = TestPlans::Holding("the plan");
const DRAFT_WITH_REPLY: &str = "draft-with-reply";
const UNSEEN_DRAFT: &str = "unseen-draft";
/// Counts unsent changes too, so agents mustn't get it.
const STORED_REVISION: u64 = 909_090_909;

fn message(id: &str, author: Value, sent: Option<u64>, body: &str) -> Value {
    let mut message = reply(id, author, sent);
    message["body"] = json!(body);
    message
}

/// Reviewer `by` sent the comment and edited it since. `other` replied twice, `by` once more, and
/// only the first reply was sent. The agent answered.
fn edited_thread(by: u64, other: u64) -> Value {
    let id = format!("sent-by-{by}");
    let unsent = |user: u64| format!("{UNSENT} reply by {user}");
    let replies = json!([
        message(
            "r1",
            reviewer(other),
            Some(2),
            &format!("reply sent by {other}")
        ),
        message("r2", reviewer(other), None, &unsent(other)),
        message("r3", agent(), None, &format!("agent answer to {by}")),
        message("r4", reviewer(by), None, &unsent(by)),
    ]);
    let as_sent = format!("comment sent by {by}");
    let fields = json!({
        "author": reviewer(by),
        "body": format!("{UNSENT} edit by {by}"),
        "content_version": 3,
        "sent": {"content_version": 2, "first": 1, "last": 1, "body": as_sent},
        "version": 9, "agent_version": 6,
        "completed": true, "completed_by": "agent", "reopened_by": reviewer(other),
        "replies": replies,
        // From the last submit here. Reviewer `by` changed something only after it.
        "unsubmitted_by": [format!("user{other}")],
    });
    thread(&id, fields)
}

fn draft(id: &str, by: u64, replies: Value) -> Value {
    let body = format!("{UNSENT} comment by {by}");
    let fields = json!({"author": reviewer(by), "body": body, "replies": replies});
    thread(id, fields)
}

fn history() -> ReviewLedger {
    let mut approval = submission(2, 6, "approve");
    approval["message"] = json!(MESSAGE);
    approval["plan_version"] = json!("v1-nats-earlier");
    let submissions = json!([
        submission(1, 5, "comment"),
        submission(1, 6, "comment"),
        approval,
    ]);
    ledger(submissions, json!([]))
}

/// A review in which two reviewers each have an unsent comment, edit and reply.
fn review_with_unsent_text(target: ReviewTarget) -> ReviewVersion {
    let answered = json!([message("r5", reviewer(5), Some(2), "reply sent to a draft")]);
    let mut threads = vec![
        edited_thread(5, 6),
        draft(UNSEEN_DRAFT, 5, json!([])),
        edited_thread(6, 5),
        draft(DRAFT_WITH_REPLY, 6, answered),
    ];
    threads[3]["unsubmitted_by"] = json!(["user6"]);
    let mut review = review(threads, history());
    review.target = target;
    ReviewVersion {
        revision: STORED_REVISION,
        review,
    }
}

fn targets() -> [ReviewTarget; 2] {
    let commit = json!({"kind": "commit", "repo_id": 42, "head_sha": "a".repeat(40)});
    let plan = json!({"kind": "plan", "plan_url": "cid:plan:pantheon%2Fatlas/abcDEF/plan"});
    [commit, plan].map(|target| serde_json::from_value(target).unwrap())
}

/// Every page of the feedback, joined as agents are told to.
async fn paged(version: &ReviewVersion) -> String {
    let mut query = FeedbackQuery {
        generation: Some(version.review.generation.clone()),
        revision: Some(feedback_revision(version).unwrap()),
        byte_offset: Some(0),
        ..Default::default()
    };
    let mut joined = String::new();
    while query.byte_offset.is_some() {
        let page = read_feedback(&PLANS, &version.review.target, version, &query)
            .await
            .unwrap();
        joined.push_str(page["text"].as_str().unwrap());
        query.byte_offset = page["next_byte_offset"].as_u64().map(|next| next as usize);
    }
    joined
}

async fn one_comment(version: &ReviewVersion, id: &str) -> Result<Value, crate::error::Error> {
    let query = FeedbackQuery {
        comment_id: Some(id.into()),
        ..Default::default()
    };
    read_feedback(&PLANS, &version.review.target, version, &query).await
}

fn with_message(sent: &[&'static str]) -> Vec<&'static str> {
    [&[MESSAGE], sent].concat()
}

const EVERYTHING: SubmissionRange = SubmissionRange {
    after: None,
    through: 2,
};

async fn told(version: &ReviewVersion, range: SubmissionRange) -> String {
    let base = "http://localhost/".parse().unwrap();
    submissions_text(version, &base, None, range).await.unwrap()
}

/// Every text agents get for `version`: its name, itself, and what it must show, in order.
async fn agent_texts(version: &ReviewVersion) -> Vec<(&'static str, String, Vec<&'static str>)> {
    let target = &version.review.target;
    let whole = read_feedback(&PLANS, target, version, &FeedbackQuery::default())
        .await
        .unwrap();
    let mut texts = vec![
        ("feedback", whole.to_string(), with_message(&SENT)),
        ("feedback pages", paged(version).await, with_message(&SENT)),
        // Also what `wait` prints.
        (
            "prompt",
            feedback_text(version, &"http://localhost/".parse().unwrap(), None)
                .await
                .unwrap(),
            SENT_BODIES.to_vec(),
        ),
        (
            "notification",
            told(version, SubmissionRange::only(2)).await,
            with_message(&SENT),
        ),
        (
            "all submissions",
            told(version, EVERYTHING).await,
            with_message(&SENT),
        ),
    ];
    for (id, expected) in [
        ("sent-by-5", &SENT[..3]),
        ("sent-by-6", &SENT[3..6]),
        (DRAFT_WITH_REPLY, &SENT[6..]),
    ] {
        let one = one_comment(version, id).await.unwrap();
        texts.push((
            "feedback for one comment",
            one.to_string(),
            with_message(expected),
        ));
    }
    texts
}

#[tokio::test]
async fn nothing_agents_get_contains_unsent_text() {
    for target in targets() {
        let version = review_with_unsent_text(target);
        for (name, text, expected) in agent_texts(&version).await {
            for hidden in [UNSENT, UNSEEN_DRAFT, &STORED_REVISION.to_string()] {
                assert!(!text.contains(hidden), "{name}: {text}");
            }
            let mut rest = text.as_str();
            for sent in expected {
                let found = rest.find(sent);
                let at = found.unwrap_or_else(|| panic!("{name}: no {sent:?} in {text}"));
                rest = &rest[at + sent.len()..];
            }
        }
        let error = one_comment(&version, UNSEEN_DRAFT).await.unwrap_err();
        assert_eq!(error.code, "comment_not_submitted");
        assert!(!error.message.contains(UNSENT));
    }
}

#[test]
fn agents_see_the_state_that_was_sent_and_who_held_something_back_then() {
    let [_, plan] = targets();
    let view = agent_view(&review_with_unsent_text(plan).review);
    let rows: Vec<_> = view
        .threads
        .iter()
        .map(|thread| {
            let state = thread.send_state.as_ref().unwrap();
            json!([
                thread.id,
                thread.body,
                thread.version,
                thread.completed,
                thread.replies.len(),
                state.body_sent,
                state.unsubmitted_by,
            ])
        })
        .collect();
    assert_eq!(
        json!(rows),
        json!([
            [
                "sent-by-5",
                "comment sent by 5",
                6,
                true,
                2,
                {"first": 1, "last": 1},
                ["user6"]
            ],
            [
                "sent-by-6",
                "comment sent by 6",
                6,
                true,
                2,
                {"first": 1, "last": 1},
                ["user5"]
            ],
            [DRAFT_WITH_REPLY, null, 5, false, 1, null, ["user6"]],
        ])
    );
}

#[tokio::test]
async fn prompts_say_that_a_draft_with_submitted_replies_is_not_submitted() {
    for target in targets() {
        let mut version = review_with_unsent_text(target);
        let base = "http://localhost/".parse().unwrap();
        let text = feedback_text(&version, &base, None).await.unwrap();
        assert!(text.contains(DRAFT_BODY), "{text}");
        // Too long for a prompt, which plan reviews then shorten.
        let sent = version.review.comments[0].sent.as_mut().unwrap();
        sent.body = Some("long ".repeat(20_000));
        let text = feedback_text(&version, &base, None).await.unwrap();
        assert!(!text.contains(UNSENT), "{text}");
        let shortened = matches!(version.review.target, ReviewTarget::Plan { .. });
        assert_eq!(text.contains(DRAFT_BODY), shortened);
        // The text about submissions is shortened for both.
        for range in [EVERYTHING, SubmissionRange::only(2)] {
            let text = told(&version, range).await;
            for expected in [
                "cut short",
                "not submitted yet by its author",
                SENT[6],
                MESSAGE,
            ] {
                assert!(text.contains(expected), "no {expected:?} in {text}");
            }
            for hidden in [UNSENT, UNSEEN_DRAFT, &STORED_REVISION.to_string()] {
                assert!(!text.contains(hidden), "{text}");
            }
        }
    }
}

/// No reviewer has a ready selection in a review with a ledger, so `ready` can't come from those.
/// The prompt text would call a review without comments an approval, so it stays unsent for one.
#[tokio::test]
async fn a_review_with_a_ledger_is_ready_once_something_was_submitted() {
    let [commit, plan] = targets();
    let drafts = || vec![draft(UNSEEN_DRAFT, 5, json!([]))];
    let version = |target: &ReviewTarget, review| {
        let mut version = review_with_unsent_text(target.clone());
        version.review = review;
        version.review.target = target.clone();
        version
    };
    let everything = review_with_unsent_text(commit.clone()).review;
    for (review, ready, prompted) in [
        (everything, true, true),
        (review(drafts(), ReviewLedger::default()), false, false),
        (review(drafts(), history()), true, false),
    ] {
        assert_eq!(agent_view(&review).has_prompt_feedback(), prompted);
        let repository = review.repository.clone().unwrap();
        let stored = version(&commit, review.clone());
        let projected = submitted_projection(Some(stored), repository, "", String::new());
        assert_eq!(projected.ready, ready);
        for target in [&commit, &plan] {
            let version = version(target, review.clone());
            for byte_offset in [None, Some(0)] {
                let query = FeedbackQuery {
                    byte_offset,
                    ..Default::default()
                };
                let read = read_feedback(&PLANS, target, &version, &query).await;
                assert_eq!(read.unwrap()["ready"], ready, "{target:?} {byte_offset:?}");
            }
        }
    }
}
