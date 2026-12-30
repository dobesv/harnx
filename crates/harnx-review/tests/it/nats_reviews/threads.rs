// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{selection, ReviewFixture};
use axum::http::{Method, StatusCode};
use serde_json::json;

async fn submitted_thread() -> (ReviewFixture, String, String, serde_json::Value) {
    let f = ReviewFixture::new().await;
    let (saved, id, generation) = f.saved_thread("reply cap").await;
    let ready = f
        .submit(
            &f.a,
            &f.alice,
            &saved,
            selection(saved["review"]["comments"].as_array().unwrap()),
        )
        .await;
    (f, id, generation, ready)
}

#[tokio::test]
async fn stale_thread_versions_conflict_for_browser_and_agent_without_changing_readiness() {
    let f = ReviewFixture::new().await;
    let (_, id, generation) = f.saved_thread("ready thread").await;
    let replied = f
        .json(
            &f.b,
            Method::POST,
            &f.reply_path(&id),
            f.bob.write(),
            Some(json!({"generation":generation,"version":1,"body":"discussion"})),
        )
        .await;
    let ready = f
        .submit(
            &f.a,
            &f.alice,
            &replied,
            selection(replied["review"]["comments"].as_array().unwrap()),
        )
        .await;
    let path = f.path();
    for (suffix, method, body) in [
        (
            "replies",
            Method::POST,
            json!({"generation":generation,"version":1,"body":"stale"}),
        ),
        (
            "completed",
            Method::PUT,
            json!({"generation":generation,"version":1,"completed":true}),
        ),
    ] {
        let response = f
            .request(
                &f.a,
                method,
                &format!("{path}/comments/{id}/{suffix}"),
                f.bob.write(),
                Some(body),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
    }
    for (tool, extra) in [
        ("reply", json!({"body":"stale"})),
        ("resolve", json!({"completed":true})),
    ] {
        let mut args = json!({"generation":generation,"comment_id":id,"version":1});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let error = f.agent_call(tool, args).await.unwrap_err();
        assert!(error.starts_with("review_conflict"), "{tool}: {error}");
    }
    assert_eq!(f.read(&f.b, &f.alice_b).await, ready);
    assert_eq!(f.feedback().await["comments"], ready["review"]["comments"]);
}

#[tokio::test]
async fn reply_count_limit_is_atomic_does_not_drop_ready_state_or_silently_truncate_discussion() {
    let (f, id, generation, ready) = submitted_thread().await;
    for version in 1..=100 {
        let result = f
            .agent_call(
                "reply",
                json!({"generation":generation,"comment_id":id,"version":version,"body":format!("reply {version}")}),
            )
            .await
            .unwrap();
        assert_eq!(result["ok"], true);
    }
    let before = f.read(&f.a, &f.alice).await;
    let overflow = f
        .agent_call(
            "reply",
            json!({"generation":generation,"comment_id":id,"version":101,"body":"too many"}),
        )
        .await
        .unwrap_err();
    assert!(overflow.starts_with("resource_limit"), "{overflow}");
    assert_eq!(f.read(&f.b, &f.alice_b).await, before);
    assert_eq!(before["review"]["reviewers"], ready["review"]["reviewers"]);
    let machine = f.feedback().await;
    assert_eq!(
        machine["comments"][0]["replies"].as_array().unwrap().len(),
        100
    );
    assert_eq!(machine["comments"][0]["content_version"], 1);
    assert_eq!(machine["comments"][0]["version"], 101);
}

#[tokio::test]
async fn old_format_agent_reply_limit_counts_human_replies() {
    let (f, id, generation, submitted) = submitted_thread().await;

    let (kv, key) = f.review_document().await;
    let stored: serde_json::Value =
        serde_json::from_slice(&kv.get(&key).await.unwrap().unwrap()).unwrap();
    assert!(
        stored.get("ledger").is_none(),
        "review must stay old-format"
    );

    let mut version = submitted["review"]["comments"][0]["version"]
        .as_u64()
        .unwrap();
    for number in 1..=100 {
        let result = f
            .json(
                &f.a,
                Method::POST,
                &f.reply_path(&id),
                f.alice.write(),
                Some(json!({"generation":generation,"version":version,"body":format!("human reply {number}")})),
            )
            .await;
        version = result["review"]["comments"][0]["version"].as_u64().unwrap();
    }

    let error = f
        .agent_call(
            "reply",
            json!({"generation":generation,"comment_id":id,"version":version,"body":"too many"}),
        )
        .await
        .unwrap_err();
    assert!(error.starts_with("resource_limit"), "{error}");
}

#[tokio::test]
async fn browser_complete_success_persists_for_all_readers_and_repeat_is_an_idempotent_no_op() {
    let f = ReviewFixture::new().await;
    let (saved, id, generation) = f.saved_thread("complete me").await;
    let path = format!("{}/completed", f.comment_path(&id));
    let body = |version: u64, completed: bool| json!({"generation":generation,"version":version,"completed":completed});
    assert_eq!(saved["review"]["comments"][0]["completed"], false);
    assert_eq!(saved["review"]["comments"][0]["version"], 1);

    // Success: the thread flips, its version and the document revision advance.
    let done = f
        .json(&f.a, Method::PUT, &path, f.bob.write(), Some(body(1, true)))
        .await;
    let comment = &done["review"]["comments"][0];
    assert_eq!(comment["completed"], true);
    assert_eq!(comment["version"], 2);
    assert_eq!(
        comment["content_version"],
        saved["review"]["comments"][0]["content_version"]
    );
    assert_eq!(comment["body"], saved["review"]["comments"][0]["body"]);
    assert!(done["revision"].as_u64() > saved["revision"].as_u64());
    assert_eq!(f.read(&f.b, &f.alice_b).await, done);

    // Repeating the same state at the current version changes nothing, including the revision.
    let repeat = f
        .json(
            &f.b,
            Method::PUT,
            &path,
            f.alice_b.write(),
            Some(body(2, true)),
        )
        .await;
    assert_eq!(repeat, done);
    assert_eq!(f.read(&f.a, &f.bob).await, done);

    // Reopening is a real change; repeating it is again a no-op.
    let reopened = f
        .json(
            &f.a,
            Method::PUT,
            &path,
            f.alice.write(),
            Some(body(2, false)),
        )
        .await;
    assert_eq!(reopened["review"]["comments"][0]["completed"], false);
    assert_eq!(reopened["review"]["comments"][0]["version"], 3);
    assert!(reopened["revision"].as_u64() > done["revision"].as_u64());
    let again = f
        .json(
            &f.b,
            Method::PUT,
            &path,
            f.alice_b.write(),
            Some(body(3, false)),
        )
        .await;
    assert_eq!(again, reopened);

    // A no-op still requires the current thread version.
    let stale = f
        .request(
            &f.a,
            Method::PUT,
            &path,
            f.alice.write(),
            Some(body(2, false)),
        )
        .await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(f.read(&f.b, &f.alice_b).await, reopened);
}
