// SPDX-License-Identifier: MIT OR Apache-2.0

//! What an agent reads and may answer while reviewers submit one after the other.

use super::desk::{on_both_shelves, outcome, waiting, Desk, Tab};
use crate::review_agent::ReviewAgent;
use harnx_review::model::ReviewTarget;
use serde_json::{json, Value};

/// In every text that a reviewer hasn't submitted when the agent reads.
const HELD: &str = "HELD-BACK";

/// An agent linked to the review that `tab` shows.
struct Linked<'a> {
    agent: ReviewAgent,
    tab: &'a Tab<'a>,
}

impl<'a> Linked<'a> {
    async fn new(desk: &Desk, tab: &'a Tab<'a>) -> Self {
        let agent = desk.agent().await;
        Self { agent, tab }
    }
    async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
        let ReviewTarget::Commit { repo_id, head_sha } = &self.tab.subject.target else {
            unreachable!("agents here read commit reviews");
        };
        self.agent.call(*repo_id, head_sha, tool, args).await
    }
    async fn read(&self) -> Value {
        self.call("feedback", json!({})).await.unwrap()
    }
    /// Resolves the only thread that agents can see.
    async fn resolves(&self) {
        let args = about(&self.read().await["comments"][0]);
        self.call("resolve", args).await.unwrap();
    }
}

/// Arguments that name `comment` at the version the agent read.
fn about(comment: &Value) -> Value {
    json!({"comment_id": comment["id"], "version": comment["version"]})
}

#[tokio::test]
async fn an_agent_answers_what_it_read_until_the_other_reviewer_submits() {
    on_both_shelves(async |desk| {
        let subject = desk.commit_review(&desk.alice).await;
        let alice = desk.tab(&desk.alice, &subject);
        let bob = desk.tab(&desk.bob, &subject);
        let linked = Linked::new(desk, &alice).await;
        let id = alice.comment("text by alice").await;
        bob.reply(&id, &format!("{HELD} reply by bob")).await;
        let drafts = linked.read().await;
        assert_eq!(
            (&drafts["ready"], &drafts["comments"]),
            (&json!(false), &json!([]))
        );

        alice.submit("a", "comment", "message by alice").await;
        let read = linked.read().await;
        assert_eq!(read["ready"], true);
        assert!(read.to_string().contains("text by alice"), "{read}");
        assert!(!read.to_string().contains(HELD), "{read}");
        let comment = &read["comments"][0];
        assert_eq!(comment["replies"], json!([]));
        let unsent = &alice.thread(&id).await["unsent"][0];
        assert_eq!(
            comment["unsubmitted_by"],
            json!([unsent["author"]["login"]])
        );
        let mut args = about(comment);
        args["body"] = json!("the agent answers");
        let answered = linked.call("reply", args.clone()).await.unwrap();
        assert!(!answered.to_string().contains(HELD), "{answered}");
        // Bob's edit of his mind, before he submits, still can't be told from the agent's side.
        args["version"] = answered["version"].clone();
        bob.reply(&id, &format!("{HELD} second reply")).await;
        let read = linked.read().await;
        assert_eq!(read["comments"][0]["version"], args["version"]);
        assert!(!read.to_string().contains(HELD), "{read}");

        bob.submit("b", "comment", "").await;
        for tool in ["reply", "resolve"] {
            let mut args = args.clone();
            if tool == "resolve" {
                args.as_object_mut().unwrap().remove("body");
            }
            let refused = linked.call(tool, args).await.unwrap_err();
            assert!(refused.starts_with("review_conflict"), "{refused}");
            assert!(!refused.contains(HELD), "{refused}");
        }
        let read = linked.read().await;
        assert_eq!(read.to_string().matches(HELD).count(), 2, "{read}");
        linked
            .call("resolve", about(&read["comments"][0]))
            .await
            .unwrap();
    })
    .await;
}

/// The agent completed the thread, so any reviewer's submitted reply opens it.
#[tokio::test]
async fn a_submitted_reply_settles_another_reviewers_pending_reopening() {
    on_both_shelves(async |desk| {
        let subject = desk.commit_review(&desk.alice).await;
        let alice = desk.tab(&desk.alice, &subject);
        let bob = desk.tab(&desk.bob, &subject);
        let linked = Linked::new(desk, &alice).await;
        let id = alice.comment("text").await;
        alice.submit("a1", "comment", "").await;
        linked.resolves().await;

        alice.complete(&id, false).await;
        // Reviewers see it open, and agents still see it completed.
        let thread = alice.thread(&id).await;
        assert_eq!(thread["completed"], false);
        assert_eq!(
            (
                &thread["unsent"][0]["reopened"],
                &thread["unsent"][0]["will_reopen"]
            ),
            (&json!(true), &json!(true))
        );
        assert_eq!(linked.read().await["comments"][0]["completed"], true);
        let reopening = alice.submit_request("comment", "").await;

        bob.reply(&id, "not done").await;
        bob.submit("b1", "comment", "").await;
        assert_eq!(linked.read().await["comments"][0]["completed"], false);
        let thread = alice.thread(&id).await;
        assert_eq!(
            (&thread["completed"], waiting(&thread)),
            (&json!(false), vec![])
        );
        // Alice's page still expects to send it, and there is nothing left of it.
        alice
            .refused("a2", &reopening, (422, "nothing_to_submit"))
            .await;
        let mut request = reopening;
        request["message"] = json!("but this is new");
        let (status, answer) = alice.submitting("a2", &request).await;
        assert_eq!((status, outcome(&answer)), (200, ("submitted", false, 3)));
        assert_eq!(answer["submission"]["threads"], 0);
    })
    .await;
}

#[tokio::test]
async fn a_submit_opens_a_thread_unless_a_human_completed_it() {
    on_both_shelves(async |desk| {
        let subject = desk.commit_review(&desk.alice).await;
        let alice = desk.tab(&desk.alice, &subject);
        let bob = desk.tab(&desk.bob, &subject);
        let linked = Linked::new(desk, &alice).await;
        let id = alice.comment("text").await;
        alice.submit("a1", "comment", "").await;

        linked.resolves().await;
        alice.edit(&id, "edited").await;
        assert_eq!(alice.thread(&id).await["unsent"][0]["will_reopen"], true);
        assert_eq!(alice.thread(&id).await["completed"], true);
        alice.submit("a2", "comment", "").await;
        assert_eq!(alice.thread(&id).await["completed"], false);

        // Alice completes it, so Bob's reply doesn't open it, and her own reopening stays hers.
        alice.complete(&id, true).await;
        alice.complete(&id, false).await;
        bob.reply(&id, "thanks").await;
        bob.submit("b1", "comment", "").await;
        assert_eq!(linked.read().await["comments"][0]["completed"], true);
        assert_eq!(waiting(&alice.thread(&id).await), [desk.alice.user]);
        alice.submit("a3", "comment", "").await;
        assert_eq!(linked.read().await["comments"][0]["completed"], false);
    })
    .await;
}
