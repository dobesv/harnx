// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{event, wait_closed};
use crate::nats_reviews::fixture::{viewed_file, ReviewFixture};
use axum::http::Method;
use futures_util::{FutureExt, StreamExt, TryStreamExt};
use harnx_review::reviews::ReviewPolicy;
use serde_json::{json, Value};
use std::{sync::atomic::Ordering, time::Duration};

async fn hint(response: &mut reqwest::Response, reason: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let text = event(response).await;
            for line in text.lines().filter_map(|line| line.strip_prefix("data: ")) {
                let data: Value = serde_json::from_str(line).unwrap();
                if data["reason"] == reason {
                    return data;
                }
            }
        }
    })
    .await
    .expect("expected revision hint was not emitted")
}

#[tokio::test]
async fn three_idle_reconciliations_repeat_complete_tuple_and_read_both_leaders() {
    let (f, comparison, mut stream) = ReviewFixture::watching(ReviewPolicy {
        reconcile_interval: Duration::from_millis(150),
        ..Default::default()
    })
    .await;
    let initial = hint(&mut stream, "initial").await;
    assert_eq!(
        initial["generation"],
        comparison["review"]["review"]["generation"]
    );
    assert_eq!(initial["review_revision"], comparison["review"]["revision"]);
    assert_eq!(initial["viewed_revision"], 0);
    let mut audit = f.auth.js.client().subscribe("$JS.API.>").await.unwrap();
    f.auth.js.query_account().await.unwrap();
    for _ in 0..3 {
        let reconcile = hint(&mut stream, "reconcile").await;
        assert_eq!(
            reconcile,
            json!({"reason":"reconcile", "generation":initial["generation"], "review_revision":initial["review_revision"], "viewed_revision":0})
        );
    }
    f.auth.js.query_account().await.unwrap();
    let mut subjects = Vec::new();
    while let Some(Some(message)) = audit.next().now_or_never() {
        subjects.push(message.subject.to_string());
    }
    for (bucket, minimum) in [("documents", 6), ("viewed", 3)] {
        let subject = format!("$JS.API.STREAM.MSG.GET.KV_harnx_review_{bucket}");
        assert!(
            subjects.iter().filter(|s| **s == subject).count() >= minimum,
            "periodic generation-fenced leader reads missing: {subjects:?}"
        );
    }
    assert!(!subjects.iter().any(|s| s.starts_with("$JS.API.DIRECT.GET")));
}

#[tokio::test]
async fn reconcile_repeats_latest_review_and_same_user_viewed_revisions_until_client_applies() {
    let (f, comparison, mut stream) = ReviewFixture::watching(ReviewPolicy {
        reconcile_interval: Duration::from_millis(150),
        ..Default::default()
    })
    .await;
    hint(&mut stream, "initial").await;
    let saved = f
        .comment(&f.a, &f.alice, &comparison, "missed by browser")
        .await;
    let generation = comparison["review"]["review"]["generation"]
        .as_str()
        .unwrap();
    let viewed = f
        .json(
            &f.a,
            Method::PUT,
            &f.endpoint("/viewed"),
            f.alice.write(),
            Some(json!({
                "generation":generation, "expected_revision":0, "file":viewed_file(&comparison)
            })),
        )
        .await;
    let expected = json!({"reason":"reconcile", "generation":generation, "review_revision":saved["revision"], "viewed_revision":viewed["revision"]});
    // Ignore notifications and the first hint, as a client whose authorized GET failed would.
    // The server cannot suppress the next identical tuple based on its own last read.
    tokio::time::timeout(Duration::from_secs(20), async {
        while hint(&mut stream, "reconcile").await != expected {}
    })
    .await
    .unwrap();
    for _ in 0..3 {
        assert_eq!(hint(&mut stream, "reconcile").await, expected);
    }
    assert_eq!(f.read(&f.b, &f.alice_b).await, saved);
    let current = f
        .json(
            &f.b,
            Method::GET,
            &format!("{}/viewed?generation={generation}", f.path()),
            f.alice_b.read(),
            None,
        )
        .await;
    assert_eq!(current, viewed);
    let mut other_user = f.stream(&f.b, &f.bob, &comparison).await;
    assert_eq!(hint(&mut other_user, "initial").await["viewed_revision"], 0);
}

#[tokio::test]
async fn reconcile_generation_fence_closes_stream_on_recreated_document() {
    let (f, comparison, mut stream) = ReviewFixture::watching(ReviewPolicy {
        reconcile_interval: Duration::from_millis(100),
        ..Default::default()
    })
    .await;
    hint(&mut stream, "initial").await;
    let kv = f
        .auth
        .js
        .get_key_value("harnx_review_documents")
        .await
        .unwrap();
    let keys: Vec<_> = kv.keys().await.unwrap().try_collect().await.unwrap();
    let key = keys.iter().find(|key| key.starts_with("r.42.")).unwrap();
    kv.delete(key).await.unwrap();
    let (_, recreated_generation) = f.opened().await;
    assert_ne!(
        recreated_generation,
        comparison["review"]["review"]["generation"]
    );
    wait_closed(Duration::from_secs(10), &mut stream)
        .await
        .expect("stale generation stream stayed open");
}

#[tokio::test]
async fn matching_idle_hints_do_not_cache_grants_or_mask_authorization_outage() {
    let (f, _, mut stream) = ReviewFixture::watching(ReviewPolicy {
        auth_interval: Duration::from_secs(2),
        reconcile_interval: Duration::from_millis(100),
        ..Default::default()
    })
    .await;
    hint(&mut stream, "initial").await;
    for _ in 0..3 {
        hint(&mut stream, "reconcile").await;
    }
    f.auth.state.outage.store(true, Ordering::SeqCst);
    wait_closed(Duration::from_secs(10), &mut stream)
        .await
        .expect("reconciliation extended a failed grant");
}
