// SPDX-License-Identifier: MIT OR Apache-2.0

//! What agents get from `reviews_feedback`, and from the plan feedback route, about submissions.

use super::desk::{on_both_shelves, Desk, Subject, Tab, ALICE};
use crate::review_agent::ReviewAgent;
use axum::http::Method;
use harnx_review::{model::ReviewTarget, reviews::SubmissionReviews};
use serde_json::{json, Value};
use std::future::Future;

const CHANGED: &str = "feedback_changed";

/// An agent linked to `subject`.
struct Reader<'a> {
    agent: ReviewAgent,
    subject: &'a Subject,
}

impl<'a> Reader<'a> {
    async fn new(desk: &Desk, subject: &'a Subject) -> Self {
        let agent = desk.agent().await;
        let generation = subject.place["generation"].as_str().unwrap();
        agent.register_for(&subject.target, generation).await;
        Self { agent, subject }
    }

    /// `reviews_feedback` with `args`, or the error text.
    async fn asks(&self, mut args: Value) -> Result<Value, String> {
        args["generation"] = self.subject.place["generation"].clone();
        match &self.subject.target {
            ReviewTarget::Commit { repo_id, head_sha } => {
                args["repo_id"] = json!(repo_id);
                args["head_sha"] = json!(head_sha);
            }
            ReviewTarget::Plan { plan_url } => args["plan_url"] = json!(plan_url),
            _ => unreachable!("agents are linked to commits and plans"),
        }
        self.agent.invoke("feedback", args).await
    }

    async fn reads(&self) -> Value {
        self.asks(json!({})).await.unwrap()
    }

    /// Reads every page, awaiting `meanwhile` after the first. Returns the text and the envelopes.
    async fn pages(&self, meanwhile: impl Future<Output = ()>) -> (String, Vec<Value>) {
        let mut page = self.asks(json!({"byte_offset": 0})).await.unwrap();
        meanwhile.await;
        let mut joined = String::new();
        let mut envelopes = Vec::new();
        loop {
            joined.push_str(page["text"].take().as_str().unwrap());
            envelopes.push(page.clone());
            if page["next_byte_offset"].is_null() {
                return (joined, envelopes);
            }
            page = self.asks(next(&page)).await.unwrap();
        }
    }
}

/// The arguments for the page after `page`.
fn next(page: &Value) -> Value {
    json!({"revision": page["revision"], "byte_offset": page["next_byte_offset"]})
}

async fn subjects(desk: &Desk) -> [Subject; 2] {
    [
        desk.plan_review().await,
        desk.commit_review(&desk.alice).await,
    ]
}

/// The feedback route that only plan reviews have.
async fn from_route(tab: &Tab<'_>) -> Value {
    let (status, answer) = tab
        .sending(Method::GET, ("/feedback", None), json!({}))
        .await;
    assert_eq!(status, 200, "{answer}");
    answer
}

#[tokio::test]
async fn a_verdict_or_a_message_alone_is_feedback() {
    on_both_shelves(async |desk| {
        for subject in subjects(desk).await {
            let reader = Reader::new(desk, &subject).await;
            let alice = desk.tab(&desk.alice, &subject);
            let bob = desk.tab(&desk.bob, &subject);
            let nothing = reader.reads().await;
            assert_eq!(nothing["ready"], false);
            assert_eq!(nothing["submissions"], json!([]));

            alice.submit("m", "comment", "only a message").await;
            let message = reader.reads().await;
            assert_eq!(message["ready"], true);
            assert_eq!(message["submissions"][0]["message"], "only a message");
            // No comments, and still nobody approved.
            assert_eq!(message["comments"], json!([]));
            assert_eq!(message["reviewers"][0]["verdict"], "comment");

            bob.submit("a", "approve", "").await;
            let approved = reader.reads().await;
            assert_eq!(approved["ready"], true);
            assert_eq!(approved["reviewers"][1]["verdict"], "approve");
            assert_eq!(approved["reviewers"][0]["verdict"], "comment");
        }
    })
    .await;
}

#[tokio::test]
async fn an_approval_says_which_plan_text_it_was_for() {
    on_both_shelves(async |desk| {
        desk.plan.set_text("approved text");
        let subject = desk.plan_review().await;
        let reader = Reader::new(desk, &subject).await;
        let alice = desk.tab(&desk.alice, &subject);
        alice.submit("c", "request_changes", "not yet").await;
        let loads = desk.plan.loads();
        assert_eq!(reader.reads().await.get("approval_note"), None);
        assert_eq!(desk.plan.loads(), loads);

        alice.submit("a", "approve", "").await;
        let current = reader.reads().await;
        let approved = &current["reviewers"][0]["plan_version"];
        assert!(approved.is_string(), "{current}");
        assert_eq!(&current["current_plan_version"], approved);
        assert_eq!(from_route(&alice).await, current);

        desk.plan.set_text("later text");
        let outdated = reader.reads().await;
        assert_eq!(&outdated["reviewers"][0]["plan_version"], approved);
        assert_ne!(&outdated["current_plan_version"], approved);
        assert_eq!(outdated["revision"], current["revision"]);
        assert_eq!(from_route(&alice).await, outdated);

        desk.plan.set_unreadable(true);
        let unknown = reader.reads().await;
        assert_eq!(unknown["current_plan_version"], json!(null));
        assert_eq!(unknown["reviewers"], current["reviewers"]);
        assert_eq!(from_route(&alice).await, unknown);
        desk.plan.set_unreadable(false);
    })
    .await;
}

/// An approval from before submissions existed has no plan version to compare.
#[tokio::test]
async fn an_upgraded_approval_has_no_plan_version() {
    on_both_shelves(async |desk| {
        let off = desk.reopened(SubmissionReviews::default()).await;
        let subject = off.plan_review().await;
        let alice = off.tab(&off.alice, &subject);
        let request = json!({"expected_revision": alice.stored().await[0], "selected": []});
        let submit = ("/submit", None);
        let (status, answer) = alice.sending(Method::POST, submit, request).await;
        assert_eq!(status, 200, "{answer}");
        let old = Reader::new(&off, &subject).await.reads().await;
        assert_eq!(old.get("submissions"), None);
        assert_eq!(old["reviewers"][0]["selected"], json!([]));

        let upgraded = Reader::new(desk, &subject).await.reads().await;
        let reviewer = &upgraded["reviewers"][0];
        assert_eq!(reviewer["verdict"], "approve");
        assert_eq!(reviewer["author"]["github_user_id"], ALICE);
        assert_eq!(reviewer.get("plan_version"), None);
        assert!(upgraded["current_plan_version"].is_string());
    })
    .await;
}

#[tokio::test]
async fn paging_goes_on_through_a_plan_change_and_unsent_writes() {
    on_both_shelves(async |desk| {
        let subject = desk.plan_review().await;
        let reader = Reader::new(desk, &subject).await;
        let alice = desk.tab(&desk.alice, &subject);
        let bob = desk.tab(&desk.bob, &subject);
        let id = alice.comment(&"long ".repeat(3000)).await;
        alice.submit("a", "approve", "").await;

        let (undisturbed, _) = reader.pages(async {}).await;
        let meanwhile = async {
            desk.plan.set_text("changed while the agent was reading");
            alice.edit(&id, "HELD-BACK edit").await;
            bob.reply(&id, "HELD-BACK reply").await;
            bob.comment("HELD-BACK comment").await;
        };
        let (joined, envelopes) = reader.pages(meanwhile).await;
        assert_eq!(joined, undisturbed);
        serde_json::from_str::<Value>(&joined).unwrap();
        assert!(envelopes.len() > 1);
        assert!(!json!(envelopes).to_string().contains("HELD-BACK"));
        let (first, last) = (&envelopes[0], envelopes.last().unwrap());
        assert_ne!(first["current_plan_version"], last["current_plan_version"]);
        assert_eq!(first["revision"], last["revision"]);
    })
    .await;
}

#[tokio::test]
async fn paging_starts_over_when_something_the_agent_can_see_changed() {
    on_both_shelves(async |desk| {
        for subject in subjects(desk).await {
            let reader = Reader::new(desk, &subject).await;
            let alice = desk.tab(&desk.alice, &subject);
            let bob = desk.tab(&desk.bob, &subject);
            let id = alice.comment(&"long ".repeat(3000)).await;
            alice.submit("a", "comment", "").await;
            for change in ["message", "completion", "deletion"] {
                let page = reader.asks(json!({"byte_offset": 0})).await.unwrap();
                match change {
                    "message" => drop(bob.submit("m", "comment", "no comments").await),
                    "completion" => drop(alice.complete(&id, true).await),
                    _ => drop(alice.delete(&id).await),
                }
                let refused = reader.asks(next(&page)).await.unwrap_err();
                assert!(refused.contains(CHANGED), "{change}: {refused}");
            }
            let gone = reader.asks(json!({"comment_id": id})).await.unwrap_err();
            assert!(gone.contains("comment_deleted"), "{gone}");
            let draft = alice.comment("never sent").await;
            alice.delete(&draft).await;
            let draft = reader.asks(json!({"comment_id": draft})).await.unwrap_err();
            assert!(draft.contains("comment_not_submitted"), "{draft}");
        }
    })
    .await;
}
