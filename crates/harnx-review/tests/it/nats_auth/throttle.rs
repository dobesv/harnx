// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{
    body, call, failure::Failure, headers, AuthFixture, ACCESS_TOKEN, MACHINE_KEY,
};
use axum::{
    http::{header, Method, StatusCode},
    response::IntoResponse,
};
use harnx_review::auth::config::OAuthProvider;
use serde_json::json;
use std::sync::atomic::Ordering;

#[tokio::test]
async fn github_throttle_classification_covers_user_service_metadata_and_contents() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let auth = f.auth().await;
    let (app, cookie, _) = f.signed_in_app("throttle", auth.clone()).await;
    for service in [false, true] {
        for path in ["/repositories/", "/repos/owner/repo", "/commits/"] {
            for secondary in [false, true] {
                let mut failure = if secondary {
                    Failure::forbidden(service, &[], "You have exceeded a secondary rate limit.")
                } else {
                    Failure::forbidden(
                        service,
                        &[("x-ratelimit-remaining", "0"), ("retry-after", "123")],
                        "private-provider-error",
                    )
                };
                failure.path = path;
                *f.state.failure.current.lock().unwrap() = Some(failure);
                f.state.failure.calls.store(0, Ordering::SeqCst);
                let error = auth
                    .browser_repository_id(&headers(&cookie), 42, None)
                    .await
                    .err()
                    .unwrap();
                assert_eq!(
                    error.status,
                    StatusCode::TOO_MANY_REQUESTS,
                    "service={service}, path={path}"
                );
                let response = error.into_response();
                assert_eq!(
                    response.headers()[header::RETRY_AFTER],
                    if secondary { "60" } else { "123" }
                );
                assert_eq!(
                    body(response).await,
                    json!({"error":"github_rate_limited", "message":"GitHub rate limit reached; wait before explicitly retrying", "retry_after_seconds": if secondary { 60 } else { 123 }})
                );
                assert_eq!(
                    f.state.failure.calls.load(Ordering::SeqCst),
                    1,
                    "throttled authorization was replayed"
                );
            }
        }
    }
    *f.state.failure.current.lock().unwrap() = None;
    assert_eq!(
        auth.browser_repository_id(&headers(&cookie), 42, None)
            .await
            .unwrap()
            .actor
            .github_user_id,
        7
    );
    assert_eq!(
        call(
            &app,
            Method::GET,
            "/review/api/auth/session",
            &headers(&cookie),
            None
        )
        .await
        .status(),
        StatusCode::OK,
        "throttling revoked browser session"
    );
}

#[tokio::test]
async fn github_throttle_error_body_and_headers_are_sanitized_and_bounded() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let github = f.github().await;
    for (status, rate_headers, text, expected_status, expected_code) in [
        (
            StatusCode::FORBIDDEN,
            vec![("x-ratelimit-remaining", "0"), ("retry-after", "71")],
            "private-provider-marker".repeat(100_000),
            StatusCode::TOO_MANY_REQUESTS,
            "github_rate_limited",
        ),
        (
            StatusCode::TOO_MANY_REQUESTS,
            vec![],
            "private-provider-marker".repeat(100_000),
            StatusCode::TOO_MANY_REQUESTS,
            "github_rate_limited",
        ),
        (
            StatusCode::FORBIDDEN,
            vec![("retry-after", "private-header-marker")],
            "private-provider-marker".to_owned(),
            StatusCode::TOO_MANY_REQUESTS,
            "github_rate_limited",
        ),
        (
            StatusCode::FORBIDDEN,
            vec![],
            "private-provider-marker".repeat(100_000),
            StatusCode::BAD_GATEWAY,
            "github_unavailable",
        ),
        (
            StatusCode::FORBIDDEN,
            vec![("x-ratelimit-remaining", "42")],
            "Resource not accessible by integration".to_owned(),
            StatusCode::FORBIDDEN,
            "repository_access_denied",
        ),
    ] {
        let mut failure = Failure::forbidden(true, &rate_headers, &text);
        failure.status = status;
        failure.headers.insert(
            "x-private-provider",
            "private-header-marker".parse().unwrap(),
        );
        failure
            .headers
            .insert(header::SET_COOKIE, "private-cookie-marker".parse().unwrap());
        *f.state.failure.current.lock().unwrap() = Some(failure);
        let error = github.authorize(&f.git.repo(), None).await.unwrap_err();
        assert_eq!(error.status, expected_status);
        let response = error.into_response();
        assert!(response.headers().get("x-private-provider").is_none());
        assert!(response.headers().get(header::SET_COOKIE).is_none());
        let value = body(response).await;
        assert_eq!(value["error"], expected_code);
        let text = value.to_string();
        assert!(
            text.len() < 256,
            "unbounded public error: {} bytes",
            text.len()
        );
        for secret in [
            "private-provider-marker",
            "private-header-marker",
            "private-cookie-marker",
            ACCESS_TOKEN,
            MACHINE_KEY,
        ] {
            assert!(!text.contains(secret));
        }
        if expected_status != StatusCode::TOO_MANY_REQUESTS {
            assert!(value.get("retry_after_seconds").is_none());
        }
    }
}

#[tokio::test]
async fn github_throttle_on_installation_token_post_is_not_replayed() {
    let f = AuthFixture::new(OAuthProvider::GithubApp).await;
    let mut failure = Failure::forbidden(false, &[("retry-after", "97")], "private-app-marker");
    failure.path = "/access_tokens";
    *f.state.failure.current.lock().unwrap() = Some(failure);
    let github = f.github().await;
    let error = github.authorize(&f.git.repo(), None).await.unwrap_err();
    assert_eq!(error.code, "github_rate_limited");
    assert_eq!(error.retry_after_seconds, Some(97));
    assert_eq!(f.state.failure.calls.load(Ordering::SeqCst), 1);
    assert_eq!(f.state.installation_calls.load(Ordering::SeqCst), 0);
    *f.state.failure.current.lock().unwrap() = None;
    assert_eq!(github.authorize(&f.git.repo(), None).await.unwrap().id, 42);
    assert_eq!(f.state.installation_calls.load(Ordering::SeqCst), 1);
}
