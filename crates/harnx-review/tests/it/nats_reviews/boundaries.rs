// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{machine_headers, ReviewFixture};
use axum::http::{Method, StatusCode};
use serde_json::json;

#[tokio::test]
async fn browser_origin_csrf_and_machine_scope_boundaries_apply_to_all_review_routes() {
    let f = ReviewFixture::new().await;
    let comparison = f.compare(&f.a, &f.alice).await;
    let generation = &comparison["review"]["review"]["generation"];
    let submit = json!({"generation":generation,"expected_revision":comparison["review"]["revision"],"selected":[]});
    let no_csrf = f
        .request(
            &f.a,
            Method::POST,
            &f.endpoint("/submit"),
            f.alice.read(),
            Some(submit.clone()),
        )
        .await;
    assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);
    let machine_submit = f
        .request(
            &f.a,
            Method::POST,
            &f.endpoint("/submit"),
            machine_headers(),
            Some(submit),
        )
        .await;
    assert_eq!(machine_submit.status(), StatusCode::FORBIDDEN);
    let machine_raw = f
        .request(
            &f.b,
            Method::GET,
            "/review/api/compare?owner=owner&repo=repo&head=main",
            machine_headers(),
            None,
        )
        .await;
    assert_eq!(machine_raw.status(), StatusCode::UNAUTHORIZED);
    let cookie_poll = f
        .request(&f.b, Method::GET, &f.machine_path(), f.alice_b.read(), None)
        .await;
    assert_eq!(cookie_poll.status(), StatusCode::UNAUTHORIZED);
    let cross_repo = f
        .request(
            &f.b,
            Method::GET,
            &f.machine_path().replace("/42/", "/43/"),
            machine_headers(),
            None,
        )
        .await;
    assert_eq!(cross_repo.status(), StatusCode::FORBIDDEN);
    let oversized = f.request(&f.a,Method::POST,&f.endpoint("/comments"),f.alice.write(),Some(json!({"generation":generation,"body":"x".repeat(16*1024+1),"locator":{"snapshot":comparison["snapshot"],"file":comparison["files"][0]},"lines":null}))).await;
    assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn cold_replica_derives_exact_quotes_retained_reads_survive_force_push_and_eviction_new_quotes_fail_410(
) {
    use crate::fixtures::git;
    use std::sync::atomic::Ordering;
    let f = ReviewFixture::new().await;
    let comparison = f.compare(&f.a, &f.alice).await;
    let file = comparison["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["new_path"] == "edit.txt")
        .unwrap();
    let create = json!({"generation":comparison["review"]["review"]["generation"],"body":"exact quote","locator":{"snapshot":comparison["snapshot"],"file":file},"lines":{"side":"new","start":2,"end":2}});
    let saved = f
        .json(
            &f.b,
            Method::POST,
            &f.endpoint("/comments"),
            f.alice_b.write(),
            Some(create.clone()),
        )
        .await;
    assert_eq!(
        saved["review"]["comments"][0]["anchor"]["quote"]["text"],
        "changed\n"
    );
    assert_eq!(
        saved["review"]["comments"][0]["anchor"]["quote"]["blob_id"],
        file["new_id"]
    );
    let selected = super::fixture::selection(saved["review"]["comments"].as_array().unwrap());
    f.submit(&f.a, &f.alice, &saved, selected).await;
    git(&f.auth.git.checkout, &["reset", "--hard", &f.auth.git.base]).await;
    tokio::fs::write(f.auth.git.checkout.join("edit.txt"), "replacement bytes\n")
        .await
        .unwrap();
    git(&f.auth.git.checkout, &["add", "."]).await;
    git(&f.auth.git.checkout, &["commit", "-m", "force pushed"]).await;
    f.auth.git.push().await;
    git(
        &f.auth.git.remote,
        &["reflog", "expire", "--expire=now", "--all"],
    )
    .await;
    git(&f.auth.git.remote, &["gc", "--prune=now"]).await;
    f.a.service.cache.sweep().await.unwrap();
    f.b.service.cache.sweep().await.unwrap();
    f.auth.state.missing_ref.store(true, Ordering::SeqCst);
    let retained = f.read(&f.a, &f.alice).await;
    assert_eq!(
        retained["review"]["comments"][0]["anchor"]["quote"]["text"],
        "changed\n"
    );
    assert_eq!(
        f.machine().await["comments"][0]["anchor"]["quote"]["text"],
        "changed\n"
    );
    for replica in [&f.a, &f.b] {
        let response = f
            .request(
                replica,
                Method::POST,
                &f.endpoint("/comments"),
                f.alice.write(),
                Some(create.clone()),
            )
            .await;
        assert_eq!(response.status(), StatusCode::GONE);
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap()["error"],
            "snapshot_unavailable"
        );
    }
    let id = retained["review"]["comments"][0]["id"].as_str().unwrap();
    let edited = f.json(&f.b,Method::PATCH,&f.comment_path(id),f.alice_b.write(),Some(json!({"generation":retained["review"]["generation"],"content_version":1,"body":"can still edit saved text"}))).await;
    assert_eq!(
        edited["review"]["comments"][0]["anchor"],
        retained["review"]["comments"][0]["anchor"]
    );
    assert_eq!(f.machine().await["ready"], false);
    f.auth.state.user_denied.store(true, Ordering::SeqCst);
    let denied = f
        .request(&f.a, Method::GET, &f.path(), f.alice.read(), None)
        .await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn oversized_machine_output_is_explicit_and_review_quota_rejection_is_atomic() {
    let f = ReviewFixture::new().await;
    let comparison = f.compare(&f.a, &f.alice).await;
    let mut saved = comparison["review"].clone();
    for _ in 0..5 {
        saved = f
            .comment(&f.a, &f.alice, &comparison, &"x".repeat(16 * 1024))
            .await;
    }
    let selected = super::fixture::selection(saved["review"]["comments"].as_array().unwrap());
    f.submit(&f.a, &f.alice, &saved, selected).await;
    let response = f
        .request(
            &f.b,
            Method::GET,
            &f.machine_path(),
            machine_headers(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let value: serde_json::Value = response.json().await.unwrap();
    assert_eq!(value["error"], "review_output_too_large");
    assert!(value["url"]
        .as_str()
        .unwrap()
        .contains("/review/owner/repo/compare/"));
    assert!(value.get("ready").is_none());
    loop {
        let previous = f.read(&f.a, &f.alice).await;
        let response = f.request(&f.a,Method::POST,&f.endpoint("/comments"),f.alice.write(),Some(json!({"generation":previous["review"]["generation"],"body":"x".repeat(16*1024),"locator":{"snapshot":comparison["snapshot"],"file":comparison["files"][0]},"lines":null}))).await;
        if response.status() == StatusCode::PAYLOAD_TOO_LARGE {
            assert_eq!(f.read(&f.b, &f.alice_b).await, previous);
            break;
        }
        assert_eq!(response.status(), StatusCode::OK);
        assert!(previous["review"]["comments"].as_array().unwrap().len() < 100);
    }
}
