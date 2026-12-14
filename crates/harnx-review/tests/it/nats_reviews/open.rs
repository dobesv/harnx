// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{machine_headers, ReviewFixture};
use crate::fixtures::request;
use axum::http::{header, HeaderMap, Method, StatusCode};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

const OPEN: &str = "/review/api/reviews/open";

#[tokio::test]
async fn http_open_creates_one_shared_generation_from_verified_pins_and_preserves_saved_state() {
    let f = ReviewFixture::new().await;
    // Build the real locator without opening a review through the compare HTTP handler.
    let comparison = f.a.service.compare(request(&f.auth.git), 42).await.unwrap();
    let snapshot = serde_json::to_value(&comparison.snapshot).unwrap();
    assert_eq!(f.machine().await["review_exists"], false);
    let (a, b) = tokio::join!(
        f.json(
            &f.a,
            Method::POST,
            OPEN,
            f.alice.write(),
            Some(snapshot.clone())
        ),
        f.json(
            &f.b,
            Method::POST,
            OPEN,
            f.alice_b.write(),
            Some(snapshot.clone())
        ),
    );
    assert_eq!(a, b);
    assert!(a["revision"].as_u64().unwrap() > 0);
    let generation = a["review"]["generation"].as_str().unwrap().to_owned();
    assert_eq!(generation.len(), 32);
    assert_eq!(
        a["review"]["target"],
        serde_json::to_value(comparison.snapshot.review_target()).unwrap()
    );
    assert_eq!(
        a["review"]["repository"],
        serde_json::to_value(&comparison.snapshot.repo).unwrap()
    );
    assert_eq!(a["review"]["comments"], json!([]));
    assert_eq!(a["review"]["reviewers"], json!({}));
    let url = url::Url::parse(a["review"]["url"].as_str().unwrap()).unwrap();
    assert_eq!(
        url.path(),
        format!(
            "/review/owner/repo/compare/{}...{}",
            comparison.snapshot.base_sha, comparison.snapshot.head_sha
        )
    );
    let query: std::collections::HashMap<_, _> = url.query_pairs().collect();
    assert_eq!(query.get("repo_id").unwrap(), "42");
    assert_eq!(
        query.get("merge_base_sha").unwrap(),
        &comparison.snapshot.merge_base_sha
    );
    assert_eq!(f.read(&f.b, &f.bob).await, a);

    let mut comparison = serde_json::to_value(comparison).unwrap();
    comparison["review"] = a;
    let saved = f
        .comment(&f.a, &f.alice, &comparison, "opened through HTTP")
        .await;
    let reopened = f
        .json(&f.b, Method::POST, OPEN, f.bob.write(), Some(snapshot))
        .await;
    assert_eq!(reopened, saved);
    assert_eq!(reopened["review"]["generation"], generation);
    assert_eq!(f.machine().await["ready"], false);
}

#[tokio::test]
async fn http_open_requires_browser_origin_csrf_and_both_repository_credentials() {
    let f = ReviewFixture::new().await;
    let comparison = f.a.service.compare(request(&f.auth.git), 42).await.unwrap();
    let snapshot = serde_json::to_value(comparison.snapshot).unwrap();
    let mut no_csrf = f.alice.write();
    no_csrf.remove("x-csrf-token");
    let mut no_origin = f.alice.write();
    no_origin.remove(header::ORIGIN);
    let mut wrong_csrf = f.alice.write();
    wrong_csrf.insert("x-csrf-token", "not-the-session-csrf".parse().unwrap());
    let mut wrong_origin = f.alice.write();
    wrong_origin.insert(header::ORIGIN, "https://attacker.example".parse().unwrap());
    let mut anonymous = f.alice.write();
    anonymous.remove(header::COOKIE);
    for (headers, status) in [
        (no_csrf, StatusCode::FORBIDDEN),
        (no_origin, StatusCode::FORBIDDEN),
        (wrong_csrf, StatusCode::FORBIDDEN),
        (wrong_origin, StatusCode::FORBIDDEN),
        (anonymous, StatusCode::UNAUTHORIZED),
        (machine_headers(), StatusCode::FORBIDDEN),
        (HeaderMap::new(), StatusCode::FORBIDDEN),
    ] {
        let response = f
            .request(&f.b, Method::POST, OPEN, headers, Some(snapshot.clone()))
            .await;
        assert_eq!(response.status(), status);
    }
    for denied in [&f.auth.state.user_denied, &f.auth.state.service_denied] {
        denied.store(true, Ordering::SeqCst);
        let response = f
            .request(
                &f.b,
                Method::POST,
                OPEN,
                f.alice.write(),
                Some(snapshot.clone()),
            )
            .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            response.json::<Value>().await.unwrap()["error"],
            "repository_access_denied"
        );
        denied.store(false, Ordering::SeqCst);
    }
    assert_eq!(f.machine().await["review_exists"], false);
    let response = f
        .request(&f.b, Method::POST, OPEN, f.alice.write(), Some(snapshot))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn http_open_rejects_tampered_locators_before_creating_review() {
    let f = ReviewFixture::new().await;
    let comparison = f.a.service.compare(request(&f.auth.git), 42).await.unwrap();
    let snapshot = serde_json::to_value(comparison.snapshot).unwrap();
    for (field, value, status) in [
        ("head_sha", json!("main"), StatusCode::BAD_REQUEST),
        (
            "merge_base_sha",
            json!(f.auth.git.feature),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let mut tampered = snapshot.clone();
        tampered[field] = value;
        let response = f
            .request(&f.b, Method::POST, OPEN, f.alice.write(), Some(tampered))
            .await;
        assert_eq!(response.status(), status, "tampered {field}");
        assert_eq!(
            response.json::<Value>().await.unwrap()["error"],
            "invalid_request"
        );
    }
    // Even an existing object cannot be opened when Contents proof names another repository.
    f.auth.state.service_contents_id.store(43, Ordering::SeqCst);
    let response = f
        .request(
            &f.b,
            Method::POST,
            OPEN,
            f.alice.write(),
            Some(snapshot.clone()),
        )
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"],
        "repository_access_denied"
    );
    f.auth.state.service_contents_id.store(0, Ordering::SeqCst);
    let mut tampered = snapshot;
    tampered["repo"]["id"] = json!(43);
    let response = f
        .request(&f.b, Method::POST, OPEN, f.alice.write(), Some(tampered))
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"],
        "ref_unavailable"
    );
    assert_eq!(f.machine().await["review_exists"], false);
}

#[tokio::test]
async fn http_open_evicted_unavailable_pins_return_410_without_replacing_retained_review() {
    let f = ReviewFixture::new().await;
    let (comparison, saved, _) = f.saved_comment("retained feedback").await;
    f.replace_published_history().await;
    f.a.service.cache.sweep().await.unwrap();
    assert!(
        !f.auth.git.root.path().join("reviews-a/42").exists(),
        "old objects must really be evicted"
    );
    f.auth.state.missing_ref.store(true, Ordering::SeqCst);
    for replica in [&f.a, &f.b] {
        let response = f
            .request(
                replica,
                Method::POST,
                OPEN,
                f.alice.write(),
                Some(comparison["snapshot"].clone()),
            )
            .await;
        assert_eq!(response.status(), StatusCode::GONE);
        assert_eq!(
            response.json::<Value>().await.unwrap()["error"],
            "snapshot_unavailable"
        );
        assert_eq!(f.read(replica, &f.alice).await, saved);
    }
}
