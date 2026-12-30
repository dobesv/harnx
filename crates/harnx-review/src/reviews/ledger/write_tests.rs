// SPDX-License-Identifier: MIT OR Apache-2.0

//! What reviewers and agents can change in a stored review with a ledger, and what each change
//! costs the other side: a refused request, or nothing.

use super::{
    store_tests::{actor, ledger_record, old_record, plan, refused, Fixture, GENERATION, PLAN},
    tests::{reply, reviewer, thread},
};
use crate::{
    auth::BrowserActor,
    error::Result,
    reviews::{
        agent_view::{agent_view, AgentThread},
        feedback::{read_feedback, test_plans::TestPlans, FeedbackQuery},
        model::{
            AddReply, DeleteComment, EditComment, ReviewAuthor, ReviewVersion, SetCompleted,
            SubmitReview,
        },
        storage::REVIEW_BYTES,
        validation::REPLIES,
        SubmissionReviews,
    },
};
use serde_json::{json, Value};

const CONFLICT: (u16, &str) = (409, "review_conflict");

/// Someone's requests about the comments of the fixture's review.
struct Requests<'a> {
    fx: &'a Fixture,
}
impl Requests<'_> {
    async fn edit(&self, id: &str, content_version: u64, body: &str) -> Result<ReviewVersion> {
        let request = EditComment {
            generation: GENERATION.into(),
            content_version,
            body: body.into(),
        };
        let store = &self.fx.store;
        store.edit_comment(&plan(), &actor(), id, &request).await
    }
    async fn delete(&self, id: &str, content_version: u64) -> Result<ReviewVersion> {
        let request = DeleteComment {
            generation: GENERATION.into(),
            content_version,
        };
        let store = &self.fx.store;
        store.delete_comment(&plan(), &actor(), id, &request).await
    }
    async fn human_reply(&self, id: &str, version: u64) -> Result<ReviewVersion> {
        let author = ReviewAuthor::from(&other_reviewer());
        let request = add_reply(version);
        let store = &self.fx.store;
        let written = store.reply(&plan(), &author, id, &request, None).await?;
        Ok(written.version)
    }
    async fn agent_reply(&self, id: &str, version: u64) -> Result<ReviewVersion> {
        let author = ReviewAuthor::Machine {
            principal: "agent".into(),
        };
        let request = add_reply(version);
        let store = &self.fx.store;
        store
            .reply_submitted(&plan(), &author, id, &request, None)
            .await
    }
    async fn human_completes(&self, id: &str, version: u64, to: bool) -> Result<ReviewVersion> {
        let actor = other_reviewer();
        let request = set_completed(version, to);
        let store = &self.fx.store;
        store.complete(&plan(), &actor, id, &request).await
    }
    async fn agent_completes(&self, id: &str, version: u64) -> Result<ReviewVersion> {
        let request = set_completed(version, true);
        let store = &self.fx.store;
        store.complete_submitted(&plan(), id, &request).await
    }
}

fn other_reviewer() -> BrowserActor {
    BrowserActor {
        github_user_id: 6,
        login: "user6".into(),
    }
}

fn add_reply(version: u64) -> AddReply {
    AddReply {
        generation: GENERATION.into(),
        version,
        body: "new reply".into(),
    }
}

fn set_completed(version: u64, completed: bool) -> SetCompleted {
    SetCompleted {
        generation: GENERATION.into(),
        version,
        completed,
    }
}

/// A review with a ledger. Reviewer 5 submitted `sent`, at version 5, and drafted `draft`.
async fn started() -> Fixture {
    let fx = Fixture::switched(SubmissionReviews::Plans);
    fx.write(&ledger_record()).await;
    fx
}

fn code(result: Result<ReviewVersion>) -> (u16, &'static str) {
    let (status, code, _) = refused(result.unwrap_err());
    (status, code)
}

fn agent_thread(version: &ReviewVersion) -> AgentThread {
    let mut threads = agent_view(&version.review).threads;
    assert_eq!(threads.len(), 1);
    threads.remove(0)
}

/// What the agent reads of the fixture's review now.
async fn feedback(fx: &Fixture) -> Value {
    let version = fx.store.read(&plan()).await.unwrap().unwrap();
    let query = FeedbackQuery::default();
    let target = &version.review.target;
    let read = read_feedback(&TestPlans::Forbidden, target, &version, &query);
    read.await.unwrap()
}

#[tokio::test]
async fn a_review_with_a_ledger_refuses_the_old_submit_and_keeps_its_record() {
    let fx = started().await;
    let before = fx.stored().await;
    let revision = fx.store.read(&plan()).await.unwrap().unwrap().revision;
    for selected in [json!([]), json!([{"id": "sent", "content_version": 2}])] {
        let request = SubmitReview {
            generation: GENERATION.into(),
            expected_revision: revision,
            selected: serde_json::from_value(selected).unwrap(),
        };
        let submitted = fx.store.submit(&plan(), &actor(), &request).await;
        assert_eq!(code(submitted), (400, "page_outdated"));
    }
    assert_eq!(fx.stored().await, before);
}

#[tokio::test]
async fn unsent_changes_leave_what_agents_read_and_check_alone() {
    let fx = started().await;
    let requests = Requests { fx: &fx };
    let before = agent_thread(&fx.store.read(&plan()).await.unwrap().unwrap());
    assert_eq!(before.version, 5);
    let read = feedback(&fx).await;

    fx.add_comment(GENERATION).await.unwrap();
    requests.edit("sent", 2, "edited").await.unwrap();
    requests.edit("draft", 2, "edited draft").await.unwrap();
    let written = requests.human_reply("sent", 6).await.unwrap();

    assert_eq!(written.review.comments[0].version, 7);
    // Down to the last byte, so that pages read before and after fit together.
    assert_eq!(feedback(&fx).await.to_string(), read.to_string());
    let stored = fx.stored().await;
    assert_eq!(stored["ledger"], ledger_record()["ledger"]);
    assert_eq!(stored["comments"][0]["sent"]["body"], "body of sent");

    // The version the agent read before all this still works.
    let replied = requests.agent_reply("sent", before.version).await.unwrap();
    let replied = agent_thread(&replied);
    assert_eq!((replied.version, replied.replies.len()), (8, 2));
    assert_ne!(feedback(&fx).await["revision"], read["revision"]);
}

#[tokio::test]
async fn changes_agents_can_see_make_their_version_old() {
    let fx = started().await;
    let requests = Requests { fx: &fx };
    let read = feedback(&fx).await;
    requests.human_completes("sent", 5, true).await.unwrap();
    let completed = feedback(&fx).await;
    assert_ne!(completed["revision"], read["revision"]);
    assert_eq!(code(requests.agent_reply("sent", 5).await), CONFLICT);
    assert_eq!(code(requests.agent_completes("sent", 5).await), CONFLICT);

    // Reopening isn't visible until it's sent.
    let reopened = requests.human_completes("sent", 6, false).await.unwrap();
    assert!(agent_thread(&reopened).completed);
    assert_eq!(feedback(&fx).await, completed);
    let resolved = requests.agent_completes("sent", 6).await.unwrap();
    assert_eq!(resolved.review.comments[0].version, 8);
    assert!(resolved.review.comments[0].reopened_by.is_some());
    // Browsers check against every change, so a page from before the agent's write is refused.
    assert_eq!(code(requests.human_reply("sent", 7).await), CONFLICT);
}

/// A write would raise the version and make other pages' requests fail for nothing.
#[tokio::test]
async fn an_edit_to_the_same_text_writes_nothing() {
    let fx = started().await;
    let before = fx.stored().await;
    let requests = Requests { fx: &fx };
    requests.edit("sent", 2, "body of sent").await.unwrap();
    assert_eq!(fx.stored().await, before);
}

#[tokio::test]
async fn deleting_a_sent_comment_tells_agents_it_is_gone() {
    let fx = started().await;
    let requests = Requests { fx: &fx };
    let written = requests.delete("draft", 2).await.unwrap();
    assert_eq!(written.review.ledger.unwrap().deleted, []);
    let read = feedback(&fx).await;
    // Edited but not sent: agents are still told only that the comment they read is gone.
    requests.edit("sent", 2, "edited").await.unwrap();
    requests.delete("sent", 3).await.unwrap();
    assert_ne!(feedback(&fx).await["revision"], read["revision"]);
    let stored = fx.stored().await;
    assert_eq!(stored["comments"], json!([]));
    assert_eq!(
        stored["ledger"]["deleted"],
        json!([{"id": "sent", "last_sent": 1}])
    );
    assert_eq!(
        stored["ledger"]["submissions"],
        ledger_record()["ledger"]["submissions"]
    );
    for (id, expected) in [
        ("sent", "comment_deleted"),
        ("draft", "comment_not_submitted"),
    ] {
        for answered in [
            requests.agent_reply(id, 5).await,
            requests.agent_completes(id, 5).await,
        ] {
            assert_eq!(code(answered), (404, expected), "{id}");
        }
    }
}

#[tokio::test]
async fn agents_cannot_answer_a_draft_until_someone_submits_a_reply_to_it() {
    let fx = started().await;
    let requests = Requests { fx: &fx };
    assert_eq!(
        code(requests.agent_reply("draft", 5).await),
        (404, "comment_not_submitted")
    );
    let mut record = ledger_record();
    record["comments"][1]["replies"] = json!([reply("r2", reviewer(6), Some(1))]);
    fx.write(&record).await;
    requests.agent_reply("draft", 5).await.unwrap();
}

/// The agent could read that reply, though the deleted comment itself was never submitted.
#[tokio::test]
async fn deleting_a_draft_with_a_submitted_reply_tells_agents_it_is_gone() {
    let fx = started().await;
    let requests = Requests { fx: &fx };
    let mut record = ledger_record();
    record["comments"][1]["replies"] = json!([reply("r2", reviewer(6), Some(1))]);
    fx.write(&record).await;
    requests.delete("draft", 2).await.unwrap();
    assert_eq!(
        fx.stored().await["ledger"]["deleted"],
        json!([{"id": "draft", "last_sent": 1}])
    );
    for answered in [
        requests.agent_reply("draft", 5).await,
        requests.agent_completes("draft", 5).await,
    ] {
        assert_eq!(code(answered), (404, "comment_deleted"));
    }
}

/// `count` replies by reviewer 6, sent in submission 1 or not at all.
fn replies(count: usize, sent: Option<u64>) -> Vec<Value> {
    (0..count)
        .map(|n| reply(&format!("{sent:?}{n}"), reviewer(6), sent))
        .collect()
}

#[tokio::test]
async fn an_agents_reply_is_refused_only_for_replies_it_can_see() {
    const FULL: (u16, &str) = (413, "resource_limit");
    let fx = started().await;
    let requests = Requests { fx: &fx };
    let unsent = replies(REPLIES, None);
    let mut record = ledger_record();
    record["comments"][0]["replies"] = json!(unsent);
    fx.write(&record).await;
    assert_eq!(code(requests.human_reply("sent", 5).await), FULL);
    requests.agent_reply("sent", 5).await.unwrap();

    // One below the limit in what it can see, and the most a thread can hold after its reply.
    record["comments"][0]["replies"] = json!([unsent, replies(REPLIES - 1, Some(1))].concat());
    fx.write(&record).await;
    let replied = requests.agent_reply("sent", 5).await.unwrap();
    assert_eq!(replied.review.comments[0].replies.len(), 2 * REPLIES);
    let seen = agent_thread(&replied);
    assert_eq!(seen.replies.len(), REPLIES);
    assert_eq!(code(requests.agent_reply("sent", seen.version).await), FULL);
    let version = replied.review.comments[0].version;
    assert_eq!(code(requests.human_reply("sent", version).await), FULL);
    // Neither side is kept from finishing the thread.
    requests
        .agent_completes("sent", seen.version)
        .await
        .unwrap();
}

/// An upgraded record can be larger than the store takes, and the store refuses any write whose
/// result doesn't fit. Deleting something larger than the growth makes room.
#[tokio::test]
async fn a_full_record_is_upgraded_by_a_delete_that_makes_enough_room() {
    let fx = Fixture::switched(SubmissionReviews::Plans);
    let requests = Requests { fx: &fx };
    let replies: Vec<Value> = (0..100)
        .map(|n| reply(&format!("h{n}"), reviewer(6), None))
        .collect();
    let mut record = old_record();
    record["comments"] = json!([
        thread("sent", json!({"replies": replies})),
        thread("small", json!({})),
        thread("large", json!({"body": ""})),
    ]);
    let size = serde_json::to_vec(&record).unwrap().len();
    record["comments"][2]["body"] = json!("x".repeat(REVIEW_BYTES - size));
    fx.write(&record).await;

    assert_eq!(
        code(requests.delete("small", 2).await),
        (413, "resource_limit")
    );
    assert_eq!(fx.stored().await, record);
    requests.delete("large", 2).await.unwrap();
    requests.delete("small", 2).await.unwrap();
    assert_eq!(fx.stored().await["comments"].as_array().unwrap().len(), 1);
}

/// Once a record is stored with a ledger, deleting always makes it smaller.
#[tokio::test]
async fn a_full_record_with_a_ledger_takes_any_delete_but_nothing_that_grows_it() {
    let fx = Fixture::switched(SubmissionReviews::Plans);
    let requests = Requests { fx: &fx };
    let mut record = ledger_record();
    let size = serde_json::to_vec(&record).unwrap().len();
    let padding = json!({"body": "", "author": reviewer(6)});
    record["comments"][1] = thread("draft", padding);
    let size = size.max(serde_json::to_vec(&record).unwrap().len());
    record["comments"][1]["body"] = json!("x".repeat(REVIEW_BYTES - size));
    fx.write(&record).await;
    assert_eq!(
        code(requests.human_reply("sent", 5).await),
        (413, "resource_limit")
    );
    assert_eq!(fx.stored().await, record);
    requests.delete("sent", 2).await.unwrap();
    let stored = fx.stored().await;
    assert_eq!(
        stored["ledger"]["deleted"],
        json!([{"id": "sent", "last_sent": 1}])
    );
    assert_eq!(stored["target"]["plan_url"], PLAN);
}
