// SPDX-License-Identifier: MIT OR Apache-2.0

//! The prompts that submits put into the logs of linked sessions.

use super::desk::{on_both_shelves, outcome, Desk, Subject};
use crate::review_agent::ReviewAgent;
use std::time::Duration;

/// How long a prompt that must not come gets to arrive after one that was sent later.
const SETTLE: Duration = Duration::from_millis(500);

async fn linked(desk: &Desk, subject: &Subject) -> ReviewAgent {
    let agent = desk.agent().await;
    let generation = subject.place["generation"].as_str().unwrap();
    agent.register_for(&subject.target, generation).await;
    agent
}

/// The session's review prompts, once there are `count`.
async fn prompted(agent: &ReviewAgent, count: usize) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let prompts = agent.review_prompts().await;
        if prompts.len() >= count {
            assert_eq!(prompts.len(), count, "{prompts:#?}");
            return prompts;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{count} expected: {prompts:#?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Checks that the session gets no more than `count` prompts, whatever is still being sent.
async fn stays_at(agent: &ReviewAgent, count: usize) {
    prompted(agent, count).await;
    tokio::time::sleep(SETTLE).await;
    prompted(agent, count).await;
}

#[tokio::test]
async fn each_submission_reaches_a_linked_session_once() {
    on_both_shelves(async |desk| {
        for subject in [
            desk.commit_review(&desk.alice).await,
            desk.plan_review().await,
        ] {
            let agent = linked(desk, &subject).await;
            let alice = desk.tab(&desk.alice, &subject);
            let bob = desk.tab(&desk.bob, &subject);
            alice.comment("text by alice").await;
            let first = alice.submit_request("request_changes", "do this").await;
            let (status, _) = alice.submitting("a1", &first).await;
            assert_eq!(status, 200);
            let told = &prompted(&agent, 1).await[0];
            for fact in [
                "Submission 1 by",
                "Request changes",
                "do this",
                "text by alice",
            ] {
                assert!(told.contains(fact), "{fact:?}: {told}");
            }

            bob.comment("text by bob").await;
            alice.comment("not sent yet").await;
            bob.submit("b1", "approve", "").await;
            let told = &prompted(&agent, 2).await[1];
            for fact in [
                "Submission 2 by",
                "text by bob",
                "other submissions: 1 thread",
            ] {
                assert!(told.contains(fact), "{fact:?}: {told}");
            }
            assert!(
                !told.contains("text by alice") && !told.contains("not sent yet"),
                "{told}"
            );

            // Alice never got the answer. Bob approves what he already approved.
            let (status, replay) = alice.submitting("a1", &first).await;
            assert_eq!((status, outcome(&replay)), (200, ("submitted", true, 1)));
            let again = bob.submit("b2", "approve", "").await;
            assert_eq!(outcome(&again), ("already_approved", false, 2));
            stays_at(&agent, 2).await;
        }
    })
    .await;
}

/// The reviewer is told that saving failed, so nobody has told the agent yet either.
#[tokio::test]
async fn a_submission_saved_without_an_answer_reaches_the_session_on_the_retry() {
    let dir = tempfile::tempdir().unwrap();
    let (desk, writes) = Desk::losing_writes(dir.path()).await;
    let subject = desk.plan_review().await;
    let agent = linked(&desk, &subject).await;
    let alice = desk.tab(&desk.alice, &subject);
    let bob = desk.tab(&desk.bob, &subject);
    alice.comment("text by alice").await;
    let request = alice.submit_request("request_changes", "").await;
    writes.lose_next();
    let (status, answer) = alice.submitting("k", &request).await;
    assert_eq!(
        (status, &answer["error"]),
        (503, &"review_unavailable".into())
    );
    assert_eq!(
        alice.review().await["submissions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Someone else's submission goes out in between and doesn't stand in for it.
    bob.submit("b", "comment", "message by bob").await;
    let told = &prompted(&agent, 1).await[0];
    assert!(!told.contains("text by alice"), "{told}");

    for _ in 0..2 {
        let (status, replay) = alice.submitting("k", &request).await;
        assert_eq!((status, outcome(&replay)), (200, ("submitted", true, 1)));
        let told = &prompted(&agent, 2).await[1];
        assert!(told.contains("text by alice"), "{told}");
        assert!(!told.contains("message by bob"), "{told}");
    }
    stays_at(&agent, 2).await;
}
