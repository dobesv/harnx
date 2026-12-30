// SPDX-License-Identifier: MIT OR Apache-2.0

//! Requests sent again because their answer was lost.

use super::desk::{on_both_shelves, outcome, waiting, Tab};
use axum::http::Method;
use serde_json::{json, Value};

const REUSED: (u16, &str) = (422, "idempotency_key_reused");

/// Sends a request again and checks that it finds submission 1 and writes nothing.
async fn assert_replays(tab: &Tab<'_>, request: &Value, first: &Value) {
    let before = tab.stored().await;
    let (status, replay) = tab.submitting("k", request).await;
    assert_eq!(
        (status, outcome(&replay)),
        (200, ("submitted", true, 1)),
        "{replay}"
    );
    assert_eq!(replay["submission"], first["submission"]);
    assert_eq!(tab.stored().await, before);
}

#[tokio::test]
async fn a_replay_leaves_later_work_unsent() {
    on_both_shelves(async |desk| {
        let subject = desk.commit_review(&desk.alice).await;
        let alice = desk.tab(&desk.alice, &subject);
        alice.comment("first").await;
        let request = alice
            .submit_request("request_changes", "see comments")
            .await;
        let (_, first) = alice.submitting("k", &request).await;
        let later = alice.comment("later").await;
        alice.submit("another", "comment", "").await;
        let last = alice.comment("last").await;
        assert_replays(&alice, &request, &first).await;
        // A page that learned of its later work still sends the same request.
        let mut updated = alice
            .submit_request("request_changes", "see comments")
            .await;
        assert_replays(&alice, &updated, &first).await;
        assert!(waiting(&alice.thread(&later).await).is_empty());
        assert_eq!(waiting(&alice.thread(&last).await), [desk.alice.user]);

        // Another verdict or message is another request.
        updated["verdict"] = json!("approve");
        alice.refused("k", &updated, REUSED).await;
        updated["verdict"] = json!("request_changes");
        updated["message"] = json!("see the comments");
        alice.refused("k", &updated, REUSED).await;
    })
    .await;
}

#[tokio::test]
async fn an_approval_replays_whatever_happened_to_the_plan() {
    on_both_shelves(async |desk| {
        let subject = desk.plan_review().await;
        let alice = desk.tab(&desk.alice, &subject);
        let request = alice.submit_request("approve", "").await;

        desk.plan.set_unreadable(true);
        alice
            .refused("k", &request, (503, "plan_store_unavailable"))
            .await;
        desk.plan.set_unreadable(false);
        let (status, first) = alice.submitting("k", &request).await;
        assert_eq!((status, outcome(&first)), (200, ("submitted", false, 1)));

        desk.plan.set_unreadable(true);
        assert_replays(&alice, &request, &first).await;
        desk.plan.set_unreadable(false);
        desk.plan.set_text("changed");
        assert_replays(&alice, &request, &first).await;
    })
    .await;
}

/// The retry starts before the first request is saved, so its own replay check finds nothing.
#[tokio::test]
async fn an_approval_saved_while_its_retry_loads_the_plan_is_found() {
    for text_changes in [false, true] {
        on_both_shelves(async |desk| {
            let subject = desk.plan_review().await;
            let alice = desk.tab(&desk.alice, &subject);
            let request = alice.submit_request("approve", "ship it").await;
            let first = alice.submitting("k", &request);
            let (saved, first_answer) = tokio::sync::oneshot::channel();
            let plan = desk.plan.clone();
            desk.plan.during_next_load(async move {
                saved.send(first.await).unwrap();
                if text_changes {
                    plan.set_text("changed");
                } else {
                    plan.set_unreadable(true);
                }
            });
            let (status, retry) = alice.submitting("k", &request).await;
            let (_, first) = first_answer.await.unwrap();
            assert_eq!(outcome(&first), ("submitted", false, 1));
            assert_eq!(
                (status, outcome(&retry)),
                (200, ("submitted", true, 1)),
                "{retry}"
            );
            assert_eq!(retry["submission"], first["submission"]);
            assert_eq!(alice.stored().await[1]["submits"], 1);
        })
        .await;
    }
}

#[tokio::test]
async fn replayed_comments_and_replies_name_the_original() {
    on_both_shelves(async |desk| {
        for subject in [
            desk.plan_review().await,
            desk.commit_review(&desk.alice).await,
        ] {
            let alice = desk.tab(&desk.alice, &subject);
            let comment = alice.comment_request("text");
            let create = || alice.sending(Method::POST, ("/comments", Some("c")), comment.clone());
            let (_, first) = create().await;
            assert_eq!(first["replayed"], false);
            let id = first["comment_id"].as_str().unwrap();
            alice.comment("from another tab").await;
            let (status, replay) = create().await;
            assert_eq!((status, &replay["replayed"]), (200, &json!(true)));
            assert_eq!(replay["comment_id"], id);

            let answer = alice.reply_request(id, "a reply").await;
            let path = format!("/comments/{id}/replies");
            let reply = || alice.sending(Method::POST, (&path, Some("r")), answer.clone());
            let (_, first) = reply().await;
            assert_eq!(first["replayed"], false);
            let newer = alice.reply(id, "from another tab").await;
            let (status, replay) = reply().await;
            assert_eq!((status, &replay["replayed"]), (200, &json!(true)));
            assert_eq!(replay["reply_id"], first["reply_id"]);
            assert_ne!(replay["reply_id"], json!(newer));
            let replies = alice.thread(id).await["replies"].as_array().unwrap().len();
            assert_eq!(replies, 2);
        }
    })
    .await;
}

/// Older versions didn't store what a request had added, so its replay can't say.
#[tokio::test]
async fn replays_of_older_records_have_no_ids() {
    on_both_shelves(async |desk| {
        let subject = desk.commit_review(&desk.alice).await;
        let alice = desk.tab(&desk.alice, &subject);
        let comment = alice.comment_request("text");
        let create = || alice.sending(Method::POST, ("/comments", Some("c")), comment.clone());
        let id = create().await.1["comment_id"].as_str().unwrap().to_owned();
        let answer = alice.reply_request(&id, "a reply").await;
        let path = format!("/comments/{id}/replies");
        let reply = || alice.sending(Method::POST, (&path, Some("r")), answer.clone());
        assert!(reply().await.1["reply_id"].is_string());

        desk.forget_what_keys_added().await;
        for (field, (status, replay)) in
            [("comment_id", create().await), ("reply_id", reply().await)]
        {
            assert_eq!((status, &replay["replayed"]), (200, &json!(true)));
            assert_eq!(replay.get(field), Some(&Value::Null), "{field}");
        }
        assert_eq!(
            alice.thread(&id).await["replies"].as_array().unwrap().len(),
            1
        );
    })
    .await;
}
