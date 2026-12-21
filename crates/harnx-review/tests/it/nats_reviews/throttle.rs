// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{selection, submit_body, ReviewFixture};
use crate::nats_auth::fixture::failure::Failure;
use axum::http::{header, Method, StatusCode};
use harnx_review::reviews::ReviewPolicy;
use serde_json::{json, Value};
use std::{sync::atomic::Ordering, time::Duration};

#[tokio::test]
async fn throttled_background_reads_and_writes_never_expose_warm_content_or_replay_mutations() {
    let f = ReviewFixture::new().await;
    let (comparison, saved, generation) = f.saved_comment("protected saved comment marker").await;
    for service in [false, true] {
        let failure = if service {
            Failure::forbidden(
                true,
                &[("retry-after", "89")],
                "You have exceeded a secondary rate limit.",
            )
        } else {
            Failure::forbidden(
                false,
                &[("x-ratelimit-remaining", "0"), ("retry-after", "89")],
                "API rate limit exceeded for private actor",
            )
        };
        *f.auth.state.failure.current.lock().unwrap() = Some(failure);
        assert_protected_reads(&f, &generation).await;
        assert_protected_writes(&f, &comparison, &saved, &generation).await;
        if service {
            // A throttled backend credential refuses the agent too, without stale content.
            let refused = f
                .agent()
                .await
                .feedback(42, &f.auth.git.feature, json!({}))
                .await
                .unwrap_err();
            assert!(refused.starts_with("github_rate_limited"), "{refused}");
        } else {
            // Browser-user throttling cannot substitute the backend credential or affect an agent.
            assert_eq!(f.feedback().await["ready"], false);
        }
        *f.auth.state.failure.current.lock().unwrap() = None;
        assert_eq!(
            f.read(&f.b, &f.alice_b).await,
            saved,
            "a rejected write changed durable state"
        );
        assert_eq!(f.feedback().await["ready"], false);
    }
    assert_explicit_submit_and_true_denial(&f, &saved).await;
}

async fn assert_protected_reads(f: &ReviewFixture, generation: &str) {
    for path in [
        f.path(),
        f.endpoint(&format!("/viewed?generation={generation}")),
        f.events_path(generation),
        "/review/api/compare?owner=owner&repo=repo&base=main&head=feature%2Fname".into(),
    ] {
        let response = f
            .request(&f.b, Method::GET, &path, f.alice_b.read(), None)
            .await;
        assert_limited(response, 89).await;
    }
}

async fn assert_protected_writes(
    f: &ReviewFixture,
    comparison: &Value,
    saved: &Value,
    generation: &str,
) {
    let id = saved["review"]["comments"][0]["id"].as_str().unwrap();
    let create = json!({"generation":generation,"body":"must not save automatically", "locator":{"snapshot":comparison["snapshot"],"file":comparison["files"][0]},"lines":null});
    let submit = submit_body(
        saved,
        selection(saved["review"]["comments"].as_array().unwrap()),
    );
    for (path, data) in [
        (
            "/review/api/file".to_owned(),
            json!({"snapshot":comparison["snapshot"],"file":comparison["files"][0]}),
        ),
        (
            "/review/api/snapshot".to_owned(),
            comparison["snapshot"].clone(),
        ),
        (f.endpoint("/comments"), create),
        (
            f.reply_path(id),
            json!({"generation":generation,"version":1,"body":"must not reply automatically"}),
        ),
        (f.endpoint("/submit"), submit.clone()),
    ] {
        let before = f.auth.state.failure.calls.load(Ordering::SeqCst);
        let response = f
            .request(&f.a, Method::POST, &path, f.alice.write(), Some(data))
            .await;
        assert_limited(response, 89).await;
        assert_eq!(
            f.auth.state.failure.calls.load(Ordering::SeqCst),
            before + 1,
            "throttled request was replayed"
        );
    }
    let response = f.request(&f.b, Method::PATCH, &f.comment_path(id), f.alice_b.write(), Some(json!({"generation":generation,"content_version":1,"body":"must not edit automatically"}))).await;
    assert_limited(response, 89).await;
    let response = f
        .request(
            &f.a,
            Method::POST,
            &f.endpoint("/submit"),
            f.alice.read(),
            Some(submit),
        )
        .await;
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "throttle bypassed CSRF"
    );
}

async fn assert_explicit_submit_and_true_denial(f: &ReviewFixture, saved: &Value) {
    let submitted = f
        .submit(
            &f.a,
            &f.alice,
            saved,
            selection(saved["review"]["comments"].as_array().unwrap()),
        )
        .await;
    assert_eq!(
        f.feedback().await["comments"],
        submitted["review"]["comments"],
        "explicit retry failed"
    );
    f.auth.state.user_denied.store(true, Ordering::SeqCst);
    let response = f
        .request(&f.b, Method::GET, &f.path(), f.alice_b.read(), None)
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(response.headers().get(header::RETRY_AFTER).is_none());
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"],
        "repository_access_denied"
    );
}

async fn assert_limited(response: reqwest::Response, seconds: u64) {
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()[header::RETRY_AFTER], seconds.to_string());
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert!(response.headers().get(header::SET_COOKIE).is_none());
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"error":"github_rate_limited","message":"GitHub rate limit reached; wait before explicitly retrying","retry_after_seconds":seconds})
    );
}

#[tokio::test]
async fn throttled_background_sse_reauthorization_closes_and_reread_is_retryable_not_denial() {
    let f = ReviewFixture::policy(ReviewPolicy {
        auth_interval: Duration::from_secs(2),
        ..Default::default()
    })
    .await;
    let (comparison, saved, generation) =
        f.saved_comment("SSE must never expose this comment").await;
    for mode in 0..3 {
        let mut stream = f.stream(&f.b, &f.alice_b, &comparison).await;
        super::events::event(&mut stream).await;
        let failure = match mode {
            0 => Failure::forbidden(
                false,
                &[("x-ratelimit-remaining", "0")],
                "private primary limit marker",
            ),
            1 => Failure::forbidden(true, &[], "You have exceeded a secondary rate limit."),
            _ => Failure::forbidden(false, &[], "Resource not accessible by integration"),
        };
        f.auth.state.failure.calls.store(0, Ordering::SeqCst);
        *f.auth.state.failure.current.lock().unwrap() = Some(failure);
        tokio::time::timeout(Duration::from_secs(30), async {
            while let Some(chunk) = stream.chunk().await.unwrap() {
                let text = std::str::from_utf8(&chunk).unwrap();
                assert!(!text.contains("SSE must never expose this comment"));
            }
        })
        .await
        .expect("failed background authorization retained SSE");
        assert_eq!(
            f.auth.state.failure.calls.load(Ordering::SeqCst),
            1,
            "SSE continued probing/replaying after throttle/denial"
        );
        let response = f
            .request(&f.a, Method::GET, &f.path(), f.alice.read(), None)
            .await;
        if mode < 2 {
            assert_limited(response, 60).await;
            let reconnect = f
                .request(
                    &f.b,
                    Method::GET,
                    &f.events_path(&generation),
                    f.alice_b.read(),
                    None,
                )
                .await;
            assert_limited(reconnect, 60).await;
        } else {
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert_eq!(
                response.json::<Value>().await.unwrap()["error"],
                "repository_access_denied"
            );
        }
        *f.auth.state.failure.current.lock().unwrap() = None;
        assert_eq!(
            f.read(&f.b, &f.alice_b).await,
            saved,
            "background failure changed session identity or saved state"
        );
    }
}
