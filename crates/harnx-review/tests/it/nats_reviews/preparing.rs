// SPDX-License-Identifier: MIT OR Apache-2.0

//! The HTTP shape of `503 preparing` on every route that may need a cold clone.

use super::fixture::{machine_headers, Replica, ReviewFixture};
use axum::http::{header, HeaderMap, Method, StatusCode};
use serde_json::{json, Value};
use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

const COMPARE: &str = "/review/api/compare?owner=owner&repo=repo&base=main&head=feature%2Fname";

/// One request a page or machine client sends, with the headers it carries.
struct Route {
    method: Method,
    path: String,
    headers: HeaderMap,
    body: Option<Value>,
}

fn routes(f: &ReviewFixture, comparison: &Value) -> Vec<Route> {
    let file = comparison["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["new_path"] == "edit.txt")
        .unwrap();
    let request =
        json!({"repo":{"owner":"owner","name":"repo"},"base":"main","head":"feature/name"});
    let route = |method: Method, path: &str, headers: HeaderMap, body: Option<Value>| Route {
        method,
        path: path.into(),
        headers,
        body,
    };
    vec![
        route(Method::GET, COMPARE, f.alice.read(), None),
        route(
            Method::POST,
            "/review/api/compare",
            f.alice.write(),
            Some(serde_json::to_value(crate::fixtures::request(&f.auth.git)).unwrap()),
        ),
        route(
            Method::POST,
            "/review/api/snapshot",
            f.alice.write(),
            Some(comparison["snapshot"].clone()),
        ),
        route(
            Method::POST,
            "/review/api/reviews/open",
            f.alice.write(),
            Some(comparison["snapshot"].clone()),
        ),
        route(
            Method::POST,
            "/review/api/file",
            f.alice.write(),
            Some(json!({"snapshot":comparison["snapshot"],"file":file})),
        ),
        route(
            Method::POST,
            "/review/api/machine/url",
            machine_headers(),
            Some(request),
        ),
    ]
}

async fn cold_replica(f: &ReviewFixture, name: &str) -> Replica {
    f.replica_with(name, 7, |limits| {
        limits.prepare_wait = Duration::from_millis(300);
    })
    .await
    .0
}

/// A cold replica answers every route with the same `preparing` body and `Retry-After`
/// within a few seconds, again on retry, and serves them all once the clone lands. A
/// comment sent meanwhile gets `preparing` too and is not saved.
#[tokio::test(flavor = "multi_thread")]
async fn http_cold_replica_answers_preparing_until_the_clone_lands() {
    let f = ReviewFixture::new().await;
    let (comparison, _) = f.opened().await;
    let cold = cold_replica(&f, "reviews-cold").await;
    let git = &f.auth.git;
    git.state.hold_git.store(true, Ordering::SeqCst);
    let mut entered = Some(git.state.entered_git.notified());
    let routes = routes(&f, &comparison);
    for _ in 0..2 {
        for route in &routes {
            let start = Instant::now();
            let response = f
                .request(
                    &cold,
                    route.method.clone(),
                    &route.path,
                    route.headers.clone(),
                    route.body.clone(),
                )
                .await;
            assert!(start.elapsed() < Duration::from_secs(5), "{}", route.path);
            assert_eq!(
                response.status(),
                StatusCode::SERVICE_UNAVAILABLE,
                "{}",
                route.path
            );
            assert_eq!(
                response.headers()[header::RETRY_AFTER],
                "2",
                "{}",
                route.path
            );
            let body: Value = response.json().await.unwrap();
            assert_eq!(
                body,
                json!({"error":"preparing","message":"cloning repository; retry shortly","retry_after_seconds":2}),
                "{}",
                route.path
            );
            if let Some(entered) = entered.take() {
                // Every later request joins the clone the first one started.
                entered.await;
            }
        }
    }
    let comment = json!({"generation":comparison["review"]["review"]["generation"], "body":"too early", "locator":{"snapshot":comparison["snapshot"],"file":comparison["files"][0]}, "lines":null});
    let response = f
        .request(
            &cold,
            Method::POST,
            &f.endpoint("/comments"),
            f.alice.write(),
            Some(comment),
        )
        .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"],
        "preparing"
    );
    git.state.hold_git.store(false, Ordering::SeqCst);
    git.state.release_git.notify_waiters();
    for route in &routes {
        let start = Instant::now();
        loop {
            let response = f
                .request(
                    &cold,
                    route.method.clone(),
                    &route.path,
                    route.headers.clone(),
                    route.body.clone(),
                )
                .await;
            if response.status() == StatusCode::OK {
                break;
            }
            assert_eq!(
                response.status(),
                StatusCode::SERVICE_UNAVAILABLE,
                "{}",
                route.path
            );
            assert!(start.elapsed() < Duration::from_secs(60), "{}", route.path);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    let review = f.read(&f.a, &f.alice).await;
    assert_eq!(review["review"]["comments"], json!([]));
}

/// A local-source request never waits on a clone or answers `preparing`.
#[tokio::test(flavor = "multi_thread")]
async fn http_local_source_never_answers_preparing() {
    let f = ReviewFixture::new().await;
    let local = f.local_replica().await;
    let git = &f.auth.git;
    git.state.hold_git.store(true, Ordering::SeqCst);
    let calls = git.state.git_calls.load(Ordering::SeqCst);
    let response = f
        .request(
            &local,
            Method::GET,
            &format!("{COMPARE}&source=local"),
            f.alice.read(),
            None,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(git.state.git_calls.load(Ordering::SeqCst), calls);
    git.state.hold_git.store(false, Ordering::SeqCst);
}

/// Feedback comes from the submitted NATS projection, not the replica's Git cache.
#[tokio::test(flavor = "multi_thread")]
async fn http_feedback_pages_preserve_pins_and_privacy_while_cold_clone_is_held() {
    let f = ReviewFixture::new().await;
    let (comparison, _, generation) = f.submitted_comment(&"é".repeat(7 * 1024)).await;
    f.comment(
        &f.a,
        &f.bob,
        &comparison,
        "private draft during preparation",
    )
    .await;
    let submitted = f.machine().await;
    let revision = submitted["revision"].as_u64().unwrap();
    let id = submitted["comments"][0]["id"].as_str().unwrap();
    let pins = format!("source=github&generation={generation}&revision={revision}&comment_id={id}");
    let cold = cold_replica(&f, "feedback-cold").await;
    let git = &f.auth.git;
    git.state.hold_git.store(true, Ordering::SeqCst);
    let entered = git.state.entered_git.notified();
    let preparing = f
        .request(&cold, Method::GET, COMPARE, f.alice.read(), None)
        .await;
    assert_eq!(preparing.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        preparing.json::<Value>().await.unwrap()["error"],
        "preparing"
    );
    entered.await;

    let mut text = String::new();
    let mut next = Some(0);
    let mut pages = 0;
    while let Some(offset) = next {
        let response = tokio::time::timeout(
            Duration::from_secs(15),
            f.request(
                &cold,
                Method::GET,
                &format!("{}?{pins}&byte_offset={offset}", f.machine_path()),
                machine_headers(),
                None,
            ),
        )
        .await
        .expect("feedback must finish before the held clone is released");
        assert_eq!(response.status(), StatusCode::OK);
        let page: Value = response.json().await.unwrap();
        assert!(serde_json::to_vec(&page).unwrap().len() <= 32 * 1024);
        assert_eq!(page["generation"], generation);
        assert_eq!(page["revision"], revision);
        assert_eq!(page["comment_id"], id);
        text.push_str(page["text"].as_str().unwrap());
        next = page["next_byte_offset"].as_u64();
        pages += 1;
    }
    assert!(pages > 1);
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), submitted);
    assert!(!text.contains("private draft during preparation"));

    // A later private write still invalidates the raw KV revision while Git is held.
    f.comment(&f.a, &f.bob, &comparison, "another private draft")
        .await;
    let stale = f
        .request(
            &cold,
            Method::GET,
            &format!("{}?{pins}&byte_offset=0", f.machine_path()),
            machine_headers(),
            None,
        )
        .await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let error: Value = stale.json().await.unwrap();
    assert_eq!(error["error"], "feedback_changed");
    assert!(error.get("text").is_none());
    git.state.hold_git.store(false, Ordering::SeqCst);
    git.state.release_git.notify_waiters();
}
