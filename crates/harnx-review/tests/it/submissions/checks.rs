// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a submit is checked against, in order, and what it does once it passes.

use super::desk::{on_both_shelves, outcome, waiting, Desk, Subject, Tab};
use axum::http::Method;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

const CHANGED: (u16, &str) = (409, "submission_changed");
const NOTHING: (u16, &str) = (422, "nothing_to_submit");
const PLAN_CHANGED: (u16, &str) = (409, "plan_changed");
const INVALID: (u16, &str) = (400, "invalid_request");

fn tabs<'a>(desk: &Desk, subject: &'a Subject) -> (Tab<'a>, Tab<'a>) {
    (desk.tab(&desk.alice, subject), desk.tab(&desk.bob, subject))
}

#[tokio::test]
async fn a_submit_sends_everything_its_reviewer_had_unsent_and_nothing_else() {
    on_both_shelves(async |desk| {
        let subject = desk.commit_review(&desk.alice).await;
        let (alice, bob) = tabs(desk, &subject);
        let own = alice.comment("by alice").await;
        let others = bob.comment("by bob").await;
        alice.reply(&others, "alice answers").await;

        let answer = alice
            .submit("one", "request_changes", "  Needs work.\n")
            .await;
        assert_eq!(outcome(&answer), ("submitted", false, 1));
        let submission = &answer["submission"];
        assert_eq!(submission["author"]["github_user_id"], desk.alice.user);
        assert_eq!(submission["verdict"], "request_changes");
        assert_eq!(submission["message"], "  Needs work.\n");
        assert_eq!(submission["threads"], 2);
        assert!(submission["submitted_at"].is_string());
        let review = &answer["review"];
        assert_eq!(review["submissions"], json!([submission]));
        assert_eq!(
            review["standing"],
            json!([{
                "author": submission["author"], "verdict": "request_changes", "submission": 1,
                "plan_version": null,
            }])
        );
        let mine = alice.thread(&own).await;
        assert_eq!(
            (&mine["original_sent"], waiting(&mine)),
            (&json!(true), vec![])
        );
        // Agents see the thread because of the reply. Its original is still Bob's to submit.
        let theirs = alice.thread(&others).await;
        assert_eq!(
            (&theirs["sent"], &theirs["original_sent"]),
            (&json!(true), &json!(false))
        );
        assert_eq!(waiting(&theirs), [desk.bob.user]);

        // An edit and a blank message.
        alice.edit(&own, "by alice, edited").await;
        assert_eq!(alice.thread(&own).await["unsent"][0]["edited"], true);
        let answer = alice.submit("two", "comment", " \n").await;
        assert_eq!(outcome(&answer), ("submitted", false, 2));
        assert_eq!(answer["submission"]["message"], Value::Null);
        // A comment leaves the earlier verdict standing.
        assert_eq!(answer["review"]["standing"][0]["submission"], 1);
    })
    .await;
}

#[tokio::test]
async fn malformed_submits_are_refused() {
    on_both_shelves(async |desk| {
        let subject = desk.plan_review().await;
        let (alice, _) = tabs(desk, &subject);
        alice.comment("text").await;
        let request = alice.submit_request("approve", "").await;
        let keyless = alice.sending(Method::POST, ("/submissions", None), request.clone());
        let (status, answer) = keyless.await;
        assert_eq!((status, &answer["error"]), (400, &json!("invalid_request")));

        let mut no_version = request.clone();
        no_version["expected"]["plan_version"] = Value::Null;
        alice.refused("k", &no_version, INVALID).await;
        let mut twice = request.clone();
        let threads = twice["expected"]["threads"].as_array_mut().unwrap();
        threads.push(threads[0].clone());
        alice.refused("k", &twice, INVALID).await;
        let mut many = request;
        let entry = &many["expected"]["threads"][0];
        let threads = (0..301).map(|n| {
            let mut entry = entry.clone();
            entry["id"] = json!(format!("{n}"));
            entry
        });
        many["expected"]["threads"] = threads.collect();
        alice.refused("k", &many, INVALID).await;
    })
    .await;
}

/// Each request here would fail every later check too, and gets the error of the first.
#[tokio::test]
async fn the_plan_is_checked_first_then_the_changes_then_whether_there_are_any() {
    on_both_shelves(async |desk| {
        let subject = desk.plan_review().await;
        let (alice, _) = tabs(desk, &subject);
        let mut request = alice.submit_request("approve", "").await;
        request["expected"]["last_submission"] = json!(9);
        desk.plan.set_text("another text");
        let message = alice.refused("k", &request, PLAN_CHANGED).await;
        assert!(message.contains("nothing was submitted"), "{message}");
        // Other verdicts aren't about one text, so they don't look at the plan.
        desk.plan.set_unreadable(true);
        for verdict in ["comment", "request_changes"] {
            request["verdict"] = json!(verdict);
            alice.refused("k", &request, CHANGED).await;
        }
        desk.plan.set_unreadable(false);
        let fresh = alice.submit_request("approve", "").await;
        request["verdict"] = json!("approve");
        request["expected"]["plan_version"] = fresh["expected"]["plan_version"].clone();
        alice.refused("k", &request, CHANGED).await;
        for verdict in ["comment", "request_changes"] {
            let nothing = alice.submit_request(verdict, " ").await;
            alice.refused("k", &nothing, NOTHING).await;
        }
    })
    .await;
}

#[tokio::test]
async fn unsent_changes_the_page_didnt_show_refuse_a_submit() {
    on_both_shelves(async |desk| {
        let subject = desk.commit_review(&desk.alice).await;
        let (alice, bob) = tabs(desk, &subject);
        let own = alice.comment("first").await;
        let others = bob.comment("by bob").await;

        let stale = alice.submit_request("comment", "").await;
        alice.edit(&own, "edited in another tab").await;
        alice.refused("k", &stale, CHANGED).await;

        let stale = alice.submit_request("comment", "").await;
        alice.reply(&others, "one").await;
        alice.refused("k", &stale, CHANGED).await;

        // The same thread again: the count and the newest id both differ.
        let stale = alice.submit_request("comment", "").await;
        alice.reply(&others, "two").await;
        alice.refused("k", &stale, CHANGED).await;
        for (field, value) in [("count", json!(1)), ("last", json!("another"))] {
            let mut request = alice.submit_request("comment", "").await;
            let mut threads = request["expected"]["threads"]
                .as_array_mut()
                .unwrap()
                .iter_mut();
            let thread = threads.find(|thread| thread["id"] == others.as_str());
            thread.unwrap()["replies"][field] = value;
            alice.refused("k", &request, CHANGED).await;
        }

        let stale = alice.submit_request("comment", "").await;
        alice.comment("second").await;
        alice.refused("k", &stale, CHANGED).await;

        let own_gone = alice.submit_request("comment", "").await;
        alice.delete(&own).await;
        alice.refused("k", &own_gone, CHANGED).await;

        // What Bob does isn't Alice's to confirm.
        let request = alice.submit_request("comment", "").await;
        bob.comment("another by bob").await;
        bob.edit(&others, "edited by bob").await;
        let (status, answer) = alice.submitting("k", &request).await;
        assert_eq!(status, 200, "{answer}");
    })
    .await;
}

#[tokio::test]
async fn a_submission_from_another_tab_refuses_the_next_submit() {
    on_both_shelves(async |desk| {
        let subject = desk.commit_review(&desk.alice).await;
        let (alice, bob) = tabs(desk, &subject);
        let stale = alice.submit_request("approve", "ship it").await;
        alice.submit("other-tab", "request_changes", "wait").await;
        alice.refused("this-tab", &stale, CHANGED).await;

        let mine = alice.submit_request("comment", "more").await;
        bob.submit("by-bob", "approve", "").await;
        let (status, answer) = alice.submitting("this-tab", &mine).await;
        assert_eq!((status, outcome(&answer)), (200, ("submitted", false, 3)));
    })
    .await;
}

/// Bob deletes a thread that only Alice's reply was unsent in, and settles a reopening of hers.
#[tokio::test]
async fn changes_that_others_undid_dont_refuse_a_submit() {
    on_both_shelves(async |desk| {
        let subject = desk.commit_review(&desk.alice).await;
        let (alice, bob) = tabs(desk, &subject);
        let deleted = bob.comment("to delete").await;
        let settled = bob.comment("to complete").await;
        bob.submit("b", "comment", "").await;
        bob.complete(&settled, true).await;
        alice.complete(&settled, false).await;
        alice.reply(&deleted, "too late").await;
        let kept = alice.comment("kept").await;
        let request = alice.submit_request("comment", "").await;
        assert_eq!(request["expected"]["threads"].as_array().unwrap().len(), 3);
        bob.delete(&deleted).await;
        bob.complete(&settled, true).await;

        let (status, answer) = alice.submitting("a", &request).await;
        assert_eq!(status, 200, "{answer}");
        assert_eq!(answer["submission"]["threads"], 1);
        assert_eq!(alice.thread(&kept).await["sent"], true);
        assert_eq!(alice.thread(&settled).await["completed"], true);

        // A reopening the page didn't know of is a change like any other.
        let stale = alice.submit_request("comment", "message").await;
        alice.complete(&settled, false).await;
        alice.refused("b", &stale, CHANGED).await;
    })
    .await;
}

#[tokio::test]
async fn approving_again_with_nothing_new_writes_nothing() {
    on_both_shelves(async |desk| {
        let subject = desk.plan_review().await;
        let (alice, _) = tabs(desk, &subject);
        let first = alice.submit("one", "approve", "").await;
        assert_eq!(outcome(&first), ("submitted", false, 1));
        assert_eq!(first["submission"]["threads"], 0);
        // The approval still stands after a comment, so it's older than the last submission.
        alice.submit("two", "comment", "a remark").await;

        let before = alice.load().await;
        let again = alice.submit("three", "approve", "").await;
        assert_eq!(outcome(&again), ("already_approved", false, 1));
        assert_eq!(again["submission"], first["submission"]);
        assert_eq!(alice.load().await, before);

        // The key wasn't used, so what it's sent with next counts.
        let stale = alice.submit_request("approve", "").await;
        alice.comment("found something").await;
        alice.refused("three", &stale, CHANGED).await;
        let used = alice.submit("three", "approve", "").await;
        assert_eq!(outcome(&used), ("submitted", false, 3));

        // An approval of an earlier text doesn't stand for this one.
        desk.plan.set_text("a new text");
        let renewed = alice.submit("four", "approve", "").await;
        assert_eq!(outcome(&renewed), ("submitted", false, 4));
        let review = alice.load().await;
        let standing = &review["review"]["review"]["standing"][0];
        assert_eq!(standing["plan_version"], review["plan_version"]);
        // Nor does one that was followed by a request for changes.
        alice.submit("five", "request_changes", "no").await;
        let renewed = alice.submit("six", "approve", "").await;
        assert_eq!(outcome(&renewed), ("submitted", false, 6));
    })
    .await;
}

#[tokio::test]
async fn an_approval_doesnt_carry_over_to_a_new_commit() {
    on_both_shelves(async |desk| {
        let subject = desk.commit_review(&desk.alice).await;
        let approved = desk
            .tab(&desk.alice, &subject)
            .submit("k", "approve", "")
            .await;
        assert_eq!(approved["review"]["standing"][0]["verdict"], "approve");
        desk.push_commit().await;
        let compared = desk.compare(&desk.alice).await;
        let review = &compared["review"]["review"];
        assert_ne!(review["target"], approved["review"]["target"]);
        assert_eq!(
            (&review["standing"], &review["submissions"]),
            (&json!([]), &json!([]))
        );
        // The same key on the new commit is another request.
        let subject = desk.commit_review(&desk.alice).await;
        let approved = desk
            .tab(&desk.alice, &subject)
            .submit("k", "approve", "")
            .await;
        assert_eq!(outcome(&approved), ("submitted", false, 1));
    })
    .await;
}

#[tokio::test]
async fn simultaneous_submits_make_one_submission() {
    on_both_shelves(async |desk| {
        let subject = desk.commit_review(&desk.alice).await;
        let (alice, _) = tabs(desk, &subject);
        alice.comment("text").await;
        let request = alice.submit_request("comment", "").await;
        let (a, b) = tokio::join!(
            tokio::spawn(alice.submitting("same", &request)),
            tokio::spawn(alice.submitting("same", &request)),
        );
        let answers = [a.unwrap(), b.unwrap()];
        let mut replayed: Vec<_> = answers.iter().map(|(_, a)| outcome(a)).collect();
        replayed.sort_unstable();
        assert_eq!(replayed, [("submitted", false, 1), ("submitted", true, 1)]);
        assert_eq!(answers[0].1["submission"], answers[1].1["submission"]);

        // Two tabs, each with its own key.
        let request = alice.submit_request("comment", "again").await;
        let (a, b) = tokio::join!(
            tokio::spawn(alice.submitting("left", &request)),
            tokio::spawn(alice.submitting("right", &request)),
        );
        let mut statuses = [a.unwrap().0, b.unwrap().0];
        statuses.sort_unstable();
        assert_eq!(statuses, [200, 409]);
        assert_eq!(
            alice.review().await["submissions"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    })
    .await;
}

#[tokio::test]
async fn a_reviewer_with_a_new_login_is_still_the_same_reviewer() {
    on_both_shelves(async |desk| {
        let subject = desk.commit_review(&desk.alice).await;
        let (before, bob) = tabs(desk, &subject);
        let own = before.comment("by the old login").await;
        let first = before.submit_request("approve", "").await;
        let submitted = before.submitting("k", &first).await.1;
        before.edit(&own, "edited by the old login").await;

        desk.f.state.renamed.store(true, Ordering::SeqCst);
        let renamed = desk.sign_in(desk.alice.user).await;
        desk.f.state.renamed.store(false, Ordering::SeqCst);
        let after = desk.tab(&renamed, &subject);
        let (status, replay) = after.submitting("k", &first).await;
        assert_eq!((status, outcome(&replay)), (200, ("submitted", true, 1)));
        assert_eq!(replay["submission"], submitted["submission"]);

        let answer = after.submit("next", "comment", "").await;
        assert_eq!(answer["submission"]["author"]["login"], "renamed-7");
        assert!(waiting(&after.thread(&own).await).is_empty());
        assert_eq!(answer["review"]["standing"].as_array().unwrap().len(), 1);

        // Another reviewer's key with the same text is theirs.
        let theirs = bob.submit("k", "approve", "").await;
        assert_eq!(outcome(&theirs), ("submitted", false, 3));
    })
    .await;
}

/// Nobody else can have deleted it, so the page is behind another tab of the same reviewer.
#[tokio::test]
async fn a_missing_own_thread_refuses_a_submit_even_if_only_a_reopening_was_expected() {
    on_both_shelves(async |desk| {
        let subject = desk.commit_review(&desk.alice).await;
        let (alice, _) = tabs(desk, &subject);
        let id = alice.comment("text").await;
        alice.submit("sent", "comment", "").await;
        alice.complete(&id, true).await;
        alice.complete(&id, false).await;
        let request = alice.submit_request("comment", "a message").await;
        assert_eq!(
            request["expected"]["threads"],
            json!([{
                "id": id, "own": true, "content_version": null, "replies": null, "reopened": true,
            }])
        );
        alice.delete(&id).await;
        alice.refused("k", &request, CHANGED).await;

        // The same in a review that never had the thread, and what `own` changes.
        let mut request = alice.submit_request("comment", "a message").await;
        let mut never = json!({
            "id": "never", "own": true, "content_version": null, "replies": null, "reopened": true,
        });
        request["expected"]["threads"] = json!([never]);
        alice.refused("k", &request, CHANGED).await;
        never["own"] = json!(false);
        request["expected"]["threads"] = json!([never]);
        let (status, answer) = alice.submitting("k", &request).await;
        assert_eq!((status, outcome(&answer)), (200, ("submitted", false, 2)));
    })
    .await;
}

#[tokio::test]
async fn approving_again_with_a_message_sends_the_message() {
    on_both_shelves(async |desk| {
        for subject in [
            desk.plan_review().await,
            desk.commit_review(&desk.alice).await,
        ] {
            let (alice, _) = tabs(desk, &subject);
            alice.submit("one", "approve", "").await;
            let again = alice.submit("two", "approve", "still good").await;
            assert_eq!(outcome(&again), ("submitted", false, 2));
            assert_eq!(again["submission"]["message"], "still good");
            assert_eq!(again["review"]["standing"][0]["submission"], 2);
        }
    })
    .await;
}
