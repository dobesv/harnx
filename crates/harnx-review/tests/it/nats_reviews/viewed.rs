// SPDX-License-Identifier: MIT OR Apache-2.0

mod worktree;

use super::fixture::{viewed_file, ReviewFixture};
use axum::http::{Method, StatusCode};
use serde_json::json;

#[tokio::test]
async fn concurrent_same_user_viewed_version_fences_loser_other_user_is_independent_and_restart_retains_state(
) {
    let f = ReviewFixture::new().await;
    let (comparison, generation) = f.opened().await;
    let left =
        json!({"generation":generation,"expected_revision":0,"file":viewed_file(&comparison)});
    let mut right = left.clone();
    right["file"]["collapsed"] = json!(false);
    let path = f.endpoint("/viewed");
    let (a, b) = tokio::join!(
        f.request(&f.a, Method::PUT, &path, f.alice.write(), Some(left)),
        f.request(&f.b, Method::PUT, &path, f.alice_b.write(), Some(right))
    );
    assert!([a.status(), b.status()].contains(&StatusCode::OK));
    assert!([a.status(), b.status()].contains(&StatusCode::CONFLICT));
    let path = f.endpoint(&format!("/viewed?generation={generation}"));
    let a = f.json(&f.a, Method::GET, &path, f.alice.read(), None).await;
    assert_eq!(
        f.json(&f.b, Method::GET, &path, f.alice_b.read(), None)
            .await,
        a
    );
    let b = f.json(&f.b, Method::GET, &path, f.bob.read(), None).await;
    assert_eq!(b["revision"], 0);
    assert_eq!(b["viewed"]["files"], json!({}));
    let reopened = harnx_review::reviews::ReviewStore::open(&f.auth.js, 1, Default::default())
        .await
        .unwrap();
    let target = serde_json::from_value(comparison["target"].clone()).unwrap();
    let restart = reopened.read_viewed(&target, &generation, 7).await.unwrap();
    assert_eq!(serde_json::to_value(restart).unwrap(), a);
    let mut changed = viewed_file(&comparison);
    changed["old_id"] = json!("a".repeat(40));
    let updated = f
        .json(
            &f.b,
            Method::PUT,
            &f.endpoint("/viewed"),
            f.alice_b.write(),
            Some(json!({"generation":generation,"expected_revision":a["revision"],"file":changed})),
        )
        .await;
    assert_eq!(updated["viewed"]["files"].as_object().unwrap().len(), 1);
    assert_ne!(updated["viewed"]["files"], a["viewed"]["files"]);
    assert_eq!(f.feedback().await["ready"], false);
}

#[tokio::test]
async fn viewed_quota_rejection_is_atomic_and_clear_entries_recovers_capacity() {
    let f = ReviewFixture::new().await;
    let (comparison, generation) = f.opened().await;
    let path = f.endpoint("/viewed");
    let mut revision = json!(0);
    let mut count = 0;
    loop {
        let mut file = viewed_file(&comparison);
        file["path"] = json!(format!("{}-{count}", "x".repeat(1024)));
        let response = f
            .request(
                &f.a,
                Method::PUT,
                &path,
                f.alice.write(),
                Some(json!({"generation":generation,"expected_revision":revision,"file":file})),
            )
            .await;
        if response.status() == StatusCode::PAYLOAD_TOO_LARGE {
            break;
        }
        assert_eq!(response.status(), StatusCode::OK);
        let state: serde_json::Value = response.json().await.unwrap();
        revision = state["revision"].clone();
        count += 1;
        assert!(count < 1000);
    }
    let read_path = f.endpoint(&format!("/viewed?generation={generation}"));
    let state = f
        .json(&f.b, Method::GET, &read_path, f.alice_b.read(), None)
        .await;
    assert_eq!(state["revision"], revision);
    assert_eq!(state["viewed"]["files"].as_object().unwrap().len(), count);
    let mut first = state["viewed"]["files"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap()
        .clone();
    first["viewed"] = json!(false);
    first["collapsed"] = json!(false);
    let removed = f
        .json(
            &f.b,
            Method::PUT,
            &path,
            f.alice_b.write(),
            Some(json!({"generation":generation,"expected_revision":revision,"file":first})),
        )
        .await;
    assert_eq!(
        removed["viewed"]["files"].as_object().unwrap().len(),
        count - 1
    );
    assert_eq!(f.feedback().await["review_exists"], true);
}
