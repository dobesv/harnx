// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{machine_headers, selection, ReviewFixture};
use axum::http::{HeaderMap, Method, StatusCode};
use serde_json::{json, Value};

fn keyed(mut headers: HeaderMap, key: &str) -> HeaderMap {
    headers.insert("idempotency-key", key.parse().unwrap());
    headers
}

fn create_body(comparison: &Value, text: &str) -> Value {
    let file = comparison["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["new_path"] == "a.txt")
        .unwrap_or(&comparison["files"][0]);
    json!({
        "generation": comparison["review"]["review"]["generation"],
        "body": text,
        "locator": {"snapshot": comparison["snapshot"], "file": file},
        "lines": null,
    })
}

fn comments(review: &Value) -> &Vec<Value> {
    review["review"]["comments"].as_array().unwrap()
}

/// The raw stored document, which (unlike responses) carries idempotency records.
async fn stored(f: &ReviewFixture) -> Value {
    let (kv, key) = f.review_document().await;
    serde_json::from_slice(&kv.get(&key).await.unwrap().unwrap()).unwrap()
}

/// An opened review and a create body for a file comment with `text`.
async fn draft_fixture(text: &str) -> (ReviewFixture, Value, Value) {
    let f = ReviewFixture::new().await;
    let (comparison, _) = f.opened().await;
    let body = create_body(&comparison, text);
    (f, comparison, body)
}

/// Alice creates a comment on replica a under `key`.
async fn alice_creates(f: &ReviewFixture, key: &str, body: &Value) -> Value {
    f.json(
        &f.a,
        Method::POST,
        &f.endpoint("/comments"),
        keyed(f.alice.write(), key),
        Some(body.clone()),
    )
    .await
}

#[tokio::test]
async fn keyed_create_repeats_return_the_original_comment_per_actor_across_replicas() {
    let (f, comparison, body) = draft_fixture("posted once").await;
    let path = f.endpoint("/comments");

    let first = alice_creates(&f, "draft-1", &body).await;
    assert_eq!(comments(&first).len(), 1);
    // Same actor, other device and replica, as after a lost response and an explicit retry.
    let repeat = f
        .json(
            &f.b,
            Method::POST,
            &path,
            keyed(f.alice_b.write(), "draft-1"),
            Some(body.clone()),
        )
        .await;
    assert_eq!(repeat, first);
    assert_eq!(f.read(&f.a, &f.bob).await, first);
    // Responses never expose the records, but the stored document keeps them as digests.
    assert!(first["review"].get("idempotency").is_none());
    let doc = stored(&f).await;
    let records = doc["idempotency"].as_array().unwrap();
    assert_eq!(records.len(), 1);
    assert!(!doc["idempotency"].to_string().contains("draft-1"));

    // A new draft gets a new key and a new comment.
    let second = alice_creates(&f, "draft-2", &body).await;
    assert_eq!(comments(&second).len(), 2);

    // Another actor's equal key never resolves to alice's comment.
    let bob = f
        .json(
            &f.a,
            Method::POST,
            &path,
            keyed(f.bob.write(), "draft-1"),
            Some(body.clone()),
        )
        .await;
    assert_eq!(comments(&bob).len(), 3);
    assert_eq!(comments(&bob)[2]["author"]["github_user_id"], 8);

    // Reusing a key for other content is rejected rather than silently answered or posted.
    let reused = f
        .request(
            &f.b,
            Method::POST,
            &path,
            keyed(f.alice_b.write(), "draft-1"),
            Some(create_body(&comparison, "edited after the lost response")),
        )
        .await;
    assert_eq!(reused.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let error: Value = reused.json().await.unwrap();
    assert_eq!(error["error"], "idempotency_key_reused");

    // Requests without a key keep their old behavior: every one creates a comment.
    let unkeyed = f.comment(&f.a, &f.alice, &comparison, "posted once").await;
    assert_eq!(comments(&unkeyed).len(), 4);
    assert_eq!(f.read(&f.b, &f.alice_b).await, unkeyed);
}

#[tokio::test]
async fn keyed_create_repeat_does_not_clear_readiness_set_after_the_original() {
    let (f, _, body) = draft_fixture("ready feedback").await;
    let path = f.endpoint("/comments");
    let created = alice_creates(&f, "ready-draft", &body).await;
    let ready = f
        .submit(&f.a, &f.alice, &created, selection(comments(&created)))
        .await;
    let repeat = f
        .json(
            &f.b,
            Method::POST,
            &path,
            keyed(f.alice_b.write(), "ready-draft"),
            Some(body),
        )
        .await;
    assert_eq!(repeat, ready);
    assert_eq!(f.machine().await["ready"], true);
}

#[tokio::test]
async fn keyed_reply_repeats_return_the_original_reply_even_with_a_stale_version() {
    let f = ReviewFixture::new().await;
    let (_, id, generation) = f.saved_thread("thread").await;
    let path = f.reply_path(&id);
    let reply = |version: u64, body: &str| json!({"generation": generation, "version": version, "body": body});

    let first = f
        .json(
            &f.a,
            Method::POST,
            &path,
            keyed(f.bob.write(), "reply-1"),
            Some(reply(1, "answer")),
        )
        .await;
    let replies = &comments(&first)[0]["replies"];
    assert_eq!(replies.as_array().unwrap().len(), 1);
    assert_eq!(comments(&first)[0]["version"], 2);

    // A retry with the version it was sent with would otherwise be a 409.
    let stale = f
        .json(
            &f.b,
            Method::POST,
            &path,
            keyed(f.bob.write(), "reply-1"),
            Some(reply(1, "answer")),
        )
        .await;
    assert_eq!(stale, first);
    // A retry after a refetch carries the new version and would otherwise post twice.
    let refetched = f
        .json(
            &f.b,
            Method::POST,
            &path,
            keyed(f.bob.write(), "reply-1"),
            Some(reply(2, "answer")),
        )
        .await;
    assert_eq!(refetched, first);
    assert_eq!(stored(&f).await["idempotency"].as_array().unwrap().len(), 1);

    let reused = f
        .request(
            &f.a,
            Method::POST,
            &path,
            keyed(f.bob.write(), "reply-1"),
            Some(reply(2, "different answer")),
        )
        .await;
    assert_eq!(reused.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // New key, new reply; another actor's equal key is their own reply.
    let second = f
        .json(
            &f.a,
            Method::POST,
            &path,
            keyed(f.bob.write(), "reply-2"),
            Some(reply(2, "answer")),
        )
        .await;
    let alice = f
        .json(
            &f.b,
            Method::POST,
            &path,
            keyed(f.alice_b.write(), "reply-1"),
            Some(reply(3, "answer")),
        )
        .await;
    assert_eq!(comments(&second)[0]["replies"].as_array().unwrap().len(), 2);
    let replies = comments(&alice)[0]["replies"].as_array().unwrap();
    assert_eq!(replies.len(), 3);
    assert_eq!(replies[2]["author"]["github_user_id"], 7);

    // Unkeyed stale replies still conflict.
    let conflict = f
        .request(
            &f.a,
            Method::POST,
            &path,
            f.bob.write(),
            Some(reply(1, "answer")),
        )
        .await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn keyed_machine_reply_repeats_post_once_and_do_not_collide_with_browser_keys() {
    let f = ReviewFixture::new().await;
    let (saved, id, generation) = f.saved_thread("submitted thread").await;
    f.submit(&f.a, &f.alice, &saved, selection(comments(&saved)))
        .await;
    let path = format!("{}/comments/{id}/replies", f.machine_path());
    let body = |version: u64| json!({"generation": generation, "version": version, "body": "bot"});
    for version in [1, 1, 2] {
        let result = f
            .json(
                &f.b,
                Method::POST,
                &path,
                keyed(machine_headers(), "bot-1"),
                Some(body(version)),
            )
            .await;
        assert_eq!(result, json!({"ok": true}));
    }
    let browser = f
        .json(
            &f.a,
            Method::POST,
            &f.reply_path(&id),
            keyed(f.alice.write(), "bot-1"),
            Some(body(2)),
        )
        .await;
    let replies = comments(&browser)[0]["replies"].as_array().unwrap();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["author"]["kind"], "machine");
    assert_eq!(replies[1]["author"]["kind"], "github");

    let mismatch = f
        .request(
            &f.b,
            Method::POST,
            &path,
            keyed(machine_headers(), "bot-1"),
            Some(json!({"generation": generation, "version": 3, "body": "other"})),
        )
        .await;
    assert_eq!(mismatch.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn keyed_machine_reply_replay_succeeds_after_the_comment_is_unsubmitted() {
    let f = ReviewFixture::new().await;
    let (comparison, generation) = f.opened().await;
    let saved = f
        .comment(&f.a, &f.alice, &comparison, "submitted thread")
        .await;
    let id = comments(&saved)[0]["id"].as_str().unwrap().to_owned();
    f.submit(&f.a, &f.alice, &saved, selection(comments(&saved)))
        .await;
    let path = format!("{}/comments/{id}/replies", f.machine_path());
    let body = json!({"generation": generation, "version": 1, "body": "bot"});
    let first = f
        .json(
            &f.b,
            Method::POST,
            &path,
            keyed(machine_headers(), "bot-1"),
            Some(body.clone()),
        )
        .await;
    assert_eq!(first, json!({"ok": true}));

    // A new comment clears alice's readiness, so the thread is no longer submitted.
    f.comment(&f.a, &f.alice, &comparison, "new draft").await;
    assert_eq!(f.machine().await["ready"], false);

    // The committed reply still answers its retry with success, without posting again.
    let replay = f
        .json(
            &f.a,
            Method::POST,
            &path,
            keyed(machine_headers(), "bot-1"),
            Some(body.clone()),
        )
        .await;
    assert_eq!(replay, json!({"ok": true}));
    let review = f.read(&f.a, &f.alice).await;
    let thread = comments(&review)
        .iter()
        .find(|c| c["id"] == id.as_str())
        .unwrap();
    assert_eq!(thread["replies"].as_array().unwrap().len(), 1);

    // A new reply still needs a submitted comment.
    let fresh = f
        .request(
            &f.a,
            Method::POST,
            &path,
            keyed(machine_headers(), "bot-2"),
            Some(json!({"generation": generation, "version": 2, "body": "bot"})),
        )
        .await;
    assert_eq!(fresh.status(), StatusCode::NOT_FOUND);
    let error: Value = fresh.json().await.unwrap();
    assert_eq!(error["error"], "comment_not_submitted");
}

#[tokio::test]
async fn keyed_create_replay_answers_before_fetching_the_pinned_file() {
    use std::sync::atomic::Ordering;
    let (f, _, body) = draft_fixture("saved before upstream failed").await;
    let path = f.endpoint("/comments");
    let first = alice_creates(&f, "draft-1", &body).await;
    f.replace_published_history().await;
    f.a.service.cache.sweep().await.unwrap();
    f.b.service.cache.sweep().await.unwrap();
    f.auth.state.missing_ref.store(true, Ordering::SeqCst);

    // The pinned file is gone, so a new create fails...
    let fresh = f
        .request(
            &f.b,
            Method::POST,
            &path,
            keyed(f.alice_b.write(), "draft-2"),
            Some(body.clone()),
        )
        .await;
    assert_eq!(fresh.status(), StatusCode::GONE);
    // ...but a retry of the committed one still gets its comment back.
    let replay = f
        .json(
            &f.b,
            Method::POST,
            &path,
            keyed(f.alice_b.write(), "draft-1"),
            Some(body.clone()),
        )
        .await;
    assert_eq!(replay, first);
    // A reused key with other content is still rejected, without fetching the pinned file.
    let mut moved = body.clone();
    moved["lines"] = json!({"side": "new", "start": 1, "end": 1});
    let reused = f
        .request(
            &f.a,
            Method::POST,
            &path,
            keyed(f.alice.write(), "draft-1"),
            Some(moved),
        )
        .await;
    assert_eq!(reused.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn keyed_create_rejects_a_reused_key_for_another_line_range_or_file() {
    let (f, comparison, body) = draft_fixture("same text").await;
    let path = f.endpoint("/comments");
    alice_creates(&f, "draft-1", &body).await;
    let mut lines = body.clone();
    lines["lines"] = json!({"side": "new", "start": 1, "end": 1});
    let mut file = body.clone();
    let files = comparison["files"].as_array().unwrap();
    let other = files
        .iter()
        .find(|candidate| **candidate != body["locator"]["file"])
        .expect("fixture comparison has a second file");
    file["locator"]["file"] = other.clone();
    for changed in [lines, file] {
        let response = f
            .request(
                &f.b,
                Method::POST,
                &path,
                keyed(f.alice_b.write(), "draft-1"),
                Some(changed),
            )
            .await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
    assert_eq!(comments(&f.read(&f.a, &f.alice).await).len(), 1);
}

#[tokio::test]
async fn concurrent_keyed_creates_on_two_replicas_post_one_comment() {
    let (f, _, body) = draft_fixture("raced").await;
    let path = f.endpoint("/comments");
    let (a, b) = tokio::join!(
        f.json(
            &f.a,
            Method::POST,
            &path,
            keyed(f.alice.write(), "race"),
            Some(body.clone()),
        ),
        f.json(
            &f.b,
            Method::POST,
            &path,
            keyed(f.alice_b.write(), "race"),
            Some(body.clone()),
        ),
    );
    assert_eq!(comments(&a).len(), 1);
    assert_eq!(comments(&b).len(), 1);
    assert_eq!(comments(&a)[0]["id"], comments(&b)[0]["id"]);
    assert_eq!(comments(&f.read(&f.a, &f.alice).await).len(), 1);
}

#[tokio::test]
async fn malformed_idempotency_keys_are_rejected_before_writing() {
    let f = ReviewFixture::new().await;
    let (comparison, _) = f.opened().await;
    let too_long = "k".repeat(129);
    for key in ["has space", "", too_long.as_str()] {
        let response = f
            .request(
                &f.a,
                Method::POST,
                &f.endpoint("/comments"),
                keyed(f.alice.write(), key),
                Some(create_body(&comparison, "never saved")),
            )
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{key:?}");
    }
    let mut repeated = keyed(f.alice.write(), "one");
    repeated.append("idempotency-key", "two".parse().unwrap());
    let response = f
        .request(
            &f.a,
            Method::POST,
            &f.endpoint("/comments"),
            repeated,
            Some(create_body(&comparison, "never saved")),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(comments(&f.read(&f.a, &f.alice).await).len(), 0);
}
