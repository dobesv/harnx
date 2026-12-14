// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::ReviewFixture;
use axum::http::{Method, StatusCode};
use futures_util::TryStreamExt;
use harnx_nats_common::leader_reads;
use harnx_review::reviews::{ReviewPolicy, ReviewStore};
use serde_json::{json, Value};
use std::time::Duration;

#[tokio::test]
async fn incompatible_retention_rejected_corrupt_record_does_not_starve_fenced_sweeper() {
    let f = ReviewFixture::new().await;
    let (comparison, _) = f.opened().await;
    let incompatible = ReviewStore::open(
        &f.auth.js,
        1,
        ReviewPolicy {
            retention: Duration::from_secs(1),
            ..Default::default()
        },
    )
    .await;
    assert!(incompatible.is_err());
    let kv = f
        .auth
        .js
        .get_key_value("harnx_review_documents")
        .await
        .unwrap();
    kv.create("r.1.corrupt", "bad-json".into()).await.unwrap();
    let keys: Vec<_> = kv.keys().await.unwrap().try_collect().await.unwrap();
    let key = keys.iter().find(|key| key.starts_with("r.42.")).unwrap();
    let mut doc = comparison["review"]["review"].clone();
    doc["updated_at"] = json!((chrono::Utc::now() - chrono::Duration::days(31)).to_rfc3339());
    kv.update(
        key,
        serde_json::to_vec(&doc).unwrap().into(),
        comparison["review"]["revision"].as_u64().unwrap(),
    )
    .await
    .unwrap();
    f.b.store.sweep().await.unwrap();
    let target = serde_json::from_value(comparison["target"].clone()).unwrap();
    assert!(f.a.store.read(&target).await.unwrap().is_none());
    assert!(leader_reads::entry(&kv, "r.1.corrupt")
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn absent_browser_read_wrong_generation_and_unsafe_viewed_inputs_fail_without_mutation() {
    let f = ReviewFixture::new().await;
    let absent = f
        .request(&f.a, Method::GET, &f.path(), f.alice.read(), None)
        .await;
    assert_eq!(absent.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        absent.json::<Value>().await.unwrap()["error"],
        "review_missing"
    );
    let (comparison, _) = f.opened().await;
    let stale = f
        .request(
            &f.b,
            Method::GET,
            &f.events_path(&"a".repeat(32)),
            f.alice_b.read(),
            None,
        )
        .await;
    assert_eq!(stale.status(), StatusCode::GONE);
    let mut file = super::fixture::viewed_file(&comparison);
    file["path"] = json!("../escape");
    let invalid = f.request(&f.a,Method::PUT,&f.endpoint("/viewed"),f.alice.write(),Some(json!({"generation":comparison["review"]["review"]["generation"],"expected_revision":0,"file":file}))).await;
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    assert_eq!(f.read(&f.b, &f.alice_b).await, comparison["review"]);
}
