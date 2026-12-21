// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{selection, submit_body, ReviewFixture};
use axum::http::{Method, StatusCode};
use futures_util::TryStreamExt;
use harnx_nats_common::leader_reads;
use harnx_review::{model::ReviewTarget, reviews::ReviewPolicy};
use serde_json::{json, Value};
use std::time::Duration;

#[tokio::test]
async fn two_devices_different_submit_selections_first_wins_retry_noop_exact_versions_only() {
    let f = ReviewFixture::new().await;
    let (saved, first, delayed) = f.competing_submissions().await;
    let comments = saved["review"]["comments"].as_array().unwrap();
    let path = f.endpoint("/submit");
    let accepted = f
        .json(
            &f.a,
            Method::POST,
            &path,
            f.alice.write(),
            Some(first.clone()),
        )
        .await;
    let conflict = f
        .request(
            &f.b,
            Method::POST,
            &path,
            f.alice_b.write(),
            Some(delayed.clone()),
        )
        .await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let retry = f
        .request(&f.b, Method::POST, &path, f.alice_b.write(), Some(delayed))
        .await;
    assert_eq!(retry.status(), StatusCode::CONFLICT);
    assert_eq!(
        f.json(&f.b, Method::POST, &path, f.alice_b.write(), Some(first))
            .await["revision"],
        accepted["revision"]
    );
    assert_eq!(f.feedback().await["comments"], json!([comments[0]]));
    let id = comments[0]["id"].as_str().unwrap();
    f.json(&f.a, Method::PATCH, &f.comment_path(id), f.alice.write(), Some(json!({"generation":saved["review"]["generation"],"content_version":1,"body":"modified"}))).await;
    let stale = f
        .request(
            &f.b,
            Method::POST,
            &path,
            f.alice_b.write(),
            Some(submit_body(&accepted, selection(&comments[..1]))),
        )
        .await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let final_browser = f.read(&f.a, &f.alice).await;
    assert!(final_browser["review"]["reviewers"].get("7").is_none());
    assert_eq!(f.feedback().await["ready"], false);
}

#[tokio::test]
async fn concurrent_unrelated_edits_survive_stale_same_comment_conflicts_and_submit_doc_revision_conflicts(
) {
    let f = ReviewFixture::new().await;
    let (_, saved) = f.two_comments().await;
    let comments = saved["review"]["comments"].as_array().unwrap();
    let generation = saved["review"]["generation"].clone();
    let path0 = format!(
        "{}/comments/{}",
        f.path(),
        comments[0]["id"].as_str().unwrap()
    );
    let path1 = format!(
        "{}/comments/{}",
        f.path(),
        comments[1]["id"].as_str().unwrap()
    );
    let edit0 = json!({"generation":generation,"content_version":1,"body":"one edited"});
    let edit1 = json!({"generation":generation,"content_version":1,"body":"two edited"});
    let (a, b) = tokio::join!(
        f.request(&f.a, Method::PATCH, &path0, f.alice.write(), Some(edit0)),
        f.request(&f.b, Method::PATCH, &path1, f.alice_b.write(), Some(edit1))
    );
    assert_eq!(a.status(), StatusCode::OK);
    assert_eq!(b.status(), StatusCode::OK);
    let current = f.read(&f.b, &f.bob).await;
    assert_eq!(current["review"]["comments"][0]["body"], "one edited");
    assert_eq!(current["review"]["comments"][1]["body"], "two edited");
    let stale_submit = f
        .request(
            &f.a,
            Method::POST,
            &f.endpoint("/submit"),
            f.alice.write(),
            Some(submit_body(
                &saved,
                selection(current["review"]["comments"].as_array().unwrap()),
            )),
        )
        .await;
    assert_eq!(stale_submit.status(), StatusCode::CONFLICT);
    let edit0 = json!({"generation":generation,"content_version":2,"body":"device a"});
    let edit1 = json!({"generation":generation,"content_version":2,"body":"device b"});
    let (a, b) = tokio::join!(
        f.request(&f.a, Method::PATCH, &path0, f.alice.write(), Some(edit0)),
        f.request(&f.b, Method::PATCH, &path0, f.alice_b.write(), Some(edit1))
    );
    let statuses = [a.status(), b.status()];
    assert!(statuses.contains(&StatusCode::OK) && statuses.contains(&StatusCode::CONFLICT));
    let final_a = f.read(&f.a, &f.alice).await;
    assert_eq!(final_a, f.read(&f.b, &f.alice_b).await);
    assert_eq!(final_a["review"]["comments"][0]["content_version"], 3);
    assert_eq!(f.feedback().await["ready"], false);
}

#[tokio::test]
async fn stale_revision_delete_cannot_sweep_successful_mutation_deleted_doc_cannot_be_resurrected()
{
    let f = ReviewFixture::new().await;
    let comparison = f.compare(&f.a, &f.alice).await;
    let initial = &comparison["review"];
    let kv = f
        .auth
        .js
        .get_key_value("harnx_review_documents")
        .await
        .unwrap();
    let keys: Vec<_> = kv.keys().await.unwrap().try_collect().await.unwrap();
    let key = &keys[0];
    let stale = leader_reads::entry(&kv, key).await.unwrap().unwrap();
    let saved = f
        .comment(&f.b, &f.alice_b, &comparison, "wins against stale sweeper")
        .await;
    assert!(kv
        .delete_expect_revision(key, Some(stale.revision))
        .await
        .is_err());
    assert_eq!(f.read(&f.a, &f.alice).await, saved);
    let current = leader_reads::entry(&kv, key).await.unwrap().unwrap();
    kv.delete_expect_revision(key, Some(current.revision))
        .await
        .unwrap();
    assert!(kv
        .update(key, current.value.clone(), current.revision)
        .await
        .is_err());
    let id = saved["review"]["comments"][0]["id"].as_str().unwrap();
    let update =
        json!({"generation":initial["review"]["generation"],"content_version":1,"body":"late"});
    let denied = f
        .request(
            &f.b,
            Method::PATCH,
            &f.comment_path(id),
            f.alice_b.write(),
            Some(update.clone()),
        )
        .await;
    assert_eq!(denied.status(), StatusCode::GONE);
    let reopened = f.compare(&f.a, &f.alice).await;
    assert_ne!(
        reopened["review"]["review"]["generation"],
        initial["review"]["generation"]
    );
    let denied = f
        .request(
            &f.a,
            Method::PATCH,
            &f.comment_path(id),
            f.alice.write(),
            Some(update),
        )
        .await;
    assert_eq!(denied.status(), StatusCode::GONE);
    assert_eq!(
        f.read(&f.b, &f.alice_b).await["review"]["comments"],
        json!([])
    );
    assert_eq!(f.feedback().await["ready"], false);
}

#[tokio::test]
async fn retention_expires_without_read_renewal_recreation_changes_generation_and_stale_viewed_is_fenced(
) {
    let f = ReviewFixture::policy(ReviewPolicy {
        retention: Duration::from_secs(2),
        ..Default::default()
    })
    .await;
    let comparison = f.compare(&f.a, &f.alice).await;
    let generation = comparison["review"]["review"]["generation"].clone();
    let target: ReviewTarget = serde_json::from_value(comparison["target"].clone()).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while f.a.store.read(&target).await.unwrap().is_some() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "retention reads renewed review unexpectedly"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(f.feedback().await["review_exists"], false);
    let recreated = f.compare(&f.b, &f.alice_b).await;
    assert_ne!(recreated["review"]["review"]["generation"], generation);
    let stale = json!({"generation":generation,"expected_revision":comparison["review"]["revision"],"selected":[]});
    let response = f
        .request(
            &f.a,
            Method::POST,
            &f.endpoint("/submit"),
            f.alice.write(),
            Some(stale),
        )
        .await;
    assert_eq!(response.status(), StatusCode::GONE);
    let response = f
        .request(
            &f.b,
            Method::GET,
            &format!(
                "{}/viewed?generation={}",
                f.path(),
                generation.as_str().unwrap()
            ),
            f.alice_b.read(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::GONE);
    let mut aged: Value = recreated["review"]["review"].clone();
    aged["updated_at"] = json!((chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339());
    let kv = f
        .auth
        .js
        .get_key_value("harnx_review_documents")
        .await
        .unwrap();
    let keys: Vec<_> = kv.keys().await.unwrap().try_collect().await.unwrap();
    kv.update(
        &keys[0],
        serde_json::to_vec(&aged).unwrap().into(),
        recreated["review"]["revision"].as_u64().unwrap(),
    )
    .await
    .unwrap();
    f.a.store.sweep().await.unwrap();
    assert!(f.b.store.read(&target).await.unwrap().is_none());
}

#[tokio::test]
async fn simultaneous_submit_different_selections_never_merge_or_replace_first_accepted_selection()
{
    let f = ReviewFixture::new().await;
    let (_, left, right) = f.competing_submissions().await;
    let path = f.endpoint("/submit");
    let barrier = tokio::sync::Barrier::new(2);
    let left_write = async {
        barrier.wait().await;
        f.request(
            &f.a,
            Method::POST,
            &path,
            f.alice.write(),
            Some(left.clone()),
        )
        .await
    };
    let right_write = async {
        barrier.wait().await;
        f.request(
            &f.b,
            Method::POST,
            &path,
            f.alice_b.write(),
            Some(right.clone()),
        )
        .await
    };
    let (a, b) = tokio::join!(left_write, right_write);
    let winner = match (a.status(), b.status()) {
        (StatusCode::OK, StatusCode::CONFLICT) => left,
        (StatusCode::CONFLICT, StatusCode::OK) => right,
        statuses => panic!("both devices changed readiness or neither succeeded: {statuses:?}"),
    };
    let browser = f.read(&f.a, &f.alice).await;
    assert_eq!(
        browser["review"]["reviewers"]["7"]["selected"],
        winner["selected"]
    );
    let machine = f.feedback().await;
    assert_eq!(machine["comments"].as_array().unwrap().len(), 1);
    assert_eq!(machine["comments"][0]["id"], winner["selected"][0]["id"]);
    assert_eq!(f.read(&f.b, &f.alice_b).await, browser);
}
