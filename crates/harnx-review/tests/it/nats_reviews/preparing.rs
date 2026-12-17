// SPDX-License-Identifier: MIT OR Apache-2.0

//! The HTTP shape of `503 preparing` on every route that may need a cold clone.

use super::fixture::{machine_headers, ReviewFixture};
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

/// A cold replica answers every route with the same `preparing` body and `Retry-After`
/// within a few seconds, again on retry, and serves them all once the clone lands. A
/// comment sent meanwhile gets `preparing` too and is not saved.
#[tokio::test(flavor = "multi_thread")]
async fn http_cold_replica_answers_preparing_until_the_clone_lands() {
    let f = ReviewFixture::new().await;
    let (comparison, _) = f.opened().await;
    let (cold, _) = f
        .replica_with("reviews-cold", 7, |limits| {
            limits.prepare_wait = Duration::from_millis(300);
        })
        .await;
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
