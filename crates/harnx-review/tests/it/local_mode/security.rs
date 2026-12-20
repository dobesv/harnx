// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{instances, settings, token_file, Local, COMPARE};
use crate::nats_auth::fixture::{body, call, AuthFixture};
use crate::security_headers::{snapshot, Case, HEADERS};
use axum::http::{header, HeaderMap, Method, StatusCode};
use harnx_review::{auth::config::OAuthProvider, listener::Bounds};
use std::{sync::atomic::Ordering, time::Duration};

#[tokio::test]
async fn local_routes_share_one_header_policy() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let local = Local::start(&f, instances(&f), token_file(&f)).await;
    local.ready().await;
    let read = local.read_headers();
    let write = local.write_headers();
    let mut no_csrf = local.write_headers();
    no_csrf.remove("x-csrf-token");
    let mut foreign_host = local.read_headers();
    foreign_host.insert(header::HOST, "evil.example".parse().unwrap());
    let mut cross_site = local.read_headers();
    cross_site.insert("sec-fetch-site", "cross-site".parse().unwrap());
    let review = format!("/api/reviews/42/{}", f.git.feature);
    let plan = "/api/plans/no-such-plan";
    let cases = vec![
        Case::new("healthz", Method::GET, "/healthz", &read),
        Case::new("index", Method::GET, "/", &read),
        Case::new("config", Method::GET, "/api/config", &read),
        Case::new("session", Method::GET, "/api/auth/session", &read),
        Case::new("compare", Method::GET, COMPARE, &read),
        Case::new("compare-host", Method::GET, COMPARE, &foreign_host),
        Case::new("compare-cross-site", Method::GET, COMPARE, &cross_site),
        Case::new("viewed", Method::GET, format!("{review}/viewed"), &read),
        Case::new("open-no-csrf", Method::POST, "/api/reviews/open", &no_csrf),
        Case::new("plan", Method::GET, plan, &read),
        Case::new(
            "plan-comment-no-csrf",
            Method::POST,
            format!("{plan}/comments"),
            &no_csrf,
        ),
        Case::new(
            "plan-comment",
            Method::POST,
            format!("{plan}/comments"),
            &write,
        ),
        Case::new("plan-page", Method::GET, "/plans/no-such-plan", &read),
        Case::new("missing", Method::GET, "/no-such-asset", &HeaderMap::new()),
    ];
    let actual = snapshot(&local.app, cases).await;
    let expected = [
        "healthz 200",
        "index 200",
        "config 200",
        "session 200",
        "compare 200",
        "compare-host 403",
        "compare-cross-site 403",
        "viewed 400",
        "open-no-csrf 403",
        "plan 400",
        "plan-comment-no-csrf 403",
        "plan-comment 422",
        "plan-page 400",
        "missing 403",
    ]
    .map(|line| format!("{line}{HEADERS}"))
    .join("\n");
    assert_eq!(actual, expected);
}

/// Local API routes sit behind the same outer bounds as OAuth mode: one request permit pool,
/// the URL limit and the request deadline, answered as 503, 413 and 504.
#[tokio::test]
async fn local_api_routes_enforce_the_shared_bounds() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let mut config = settings(&f, instances(&f), token_file(&f), Duration::from_secs(10));
    config.bounds = Bounds::new(1, 512, Duration::from_secs(2));
    let local = Local::from_settings(config).await.unwrap();
    local.ready().await;
    let read = local.read_headers();
    let review = format!("/api/reviews/42/{}", f.git.feature);
    let plan = "/api/plans/no-such-plan";

    // Hold the review's repository check at GitHub: it takes the only permit.
    *f.state.failure.hold.lock().unwrap() = Some("/repositories/");
    let held = {
        let app = local.app.clone();
        let (path, headers) = (review.clone(), read.clone());
        tokio::spawn(async move { call(&app, Method::GET, &path, &headers, None).await })
    };
    f.state.failure.held.notified().await;
    for path in ["/api/auth/session", review.as_str(), plan] {
        let response = call(&local.app, Method::GET, path, &read, None).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert_eq!(body(response).await["error"], "busy", "{path}");
    }
    // The held request runs into the deadline: 504, not the old 503.
    let response = held.await.unwrap();
    assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(response.headers()["referrer-policy"], "no-referrer");
    assert_eq!(body(response).await["error"], "request_timeout");
    *f.state.failure.hold.lock().unwrap() = None;

    // The permit is back, and over-long URLs are refused before any handler runs.
    let (status, _) = local.get("/api/auth/session").await;
    assert_eq!(status, StatusCode::OK);
    let long = "a".repeat(600);
    for path in [
        format!("/api/auth/session?pad={long}"),
        format!("{review}?pad={long}"),
        format!("{plan}?pad={long}"),
    ] {
        let response = call(&local.app, Method::GET, &path, &read, None).await;
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE, "{path}");
    }
}

/// GitHub routes the mock received since `from`, as `side METHOD template` lines.
fn github_since(f: &AuthFixture, from: usize) -> Vec<String> {
    f.state.log.lock().unwrap()[from..]
        .iter()
        .map(|request| request.route())
        .collect()
}

/// The local access check proves the repository once; compare and file reuse that proof
/// instead of authorizing again in the service.
#[tokio::test]
async fn local_compare_and_file_authorize_once() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let local = Local::start(&f, instances(&f), token_file(&f)).await;
    local.ready().await;
    let (status, comparison) = local.get(COMPARE).await;
    assert_eq!(status, StatusCode::OK, "{comparison}");

    let one_pass = [
        "backend GET /repos/{owner}/{repo}",
        "backend GET /repos/{owner}/{repo}/commits/{ref}",
        "backend POST /graphql VerifyCommit",
    ];
    let logged = f.state.log.lock().unwrap().len();
    let (status, again) = local.get(COMPARE).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    let mut routes = github_since(&f, logged);
    routes.sort();
    let mut expected = one_pass.to_vec();
    // The pull-request lookup is compare's own work, not authorization.
    expected.insert(2, "backend GET /repos/{owner}/{repo}/pulls");
    assert_eq!(routes, expected, "compare");

    let logged = f.state.log.lock().unwrap().len();
    let file = comparison["files"][0].clone();
    let request = serde_json::json!({"snapshot": comparison["snapshot"], "file": file});
    let (status, content) = local
        .send(Method::POST, "/api/file", &local.write_headers(), request)
        .await;
    assert_eq!(status, StatusCode::OK, "{content}");
    let mut routes = github_since(&f, logged);
    routes.sort();
    assert_eq!(routes, one_pass, "file");
}

/// The local event stream: same Host/cross-site guard as the other API routes, stays open
/// while each periodic recheck passes, and closes once the token loses the repository.
#[tokio::test]
async fn local_event_stream_rechecks_and_keeps_the_request_guard() {
    use http_body_util::BodyExt;
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let mut settings = settings(&f, instances(&f), token_file(&f), Duration::from_secs(10));
    // A recheck runs every half interval, so the 3s window below sees about three of them.
    settings.policy.auth_interval = Duration::from_secs(2);
    let local = Local::from_settings(settings).await.unwrap();
    local.ready().await;
    let (status, comparison) = local.get(COMPARE).await;
    assert_eq!(status, StatusCode::OK, "{comparison}");
    let generation = comparison["review"]["review"]["generation"]
        .as_str()
        .unwrap();
    let path = super::review_path(&comparison, &format!("/events?generation={generation}"));

    let mut foreign_host = local.read_headers();
    foreign_host.insert(header::HOST, "evil.example".parse().unwrap());
    let mut cross_site = local.read_headers();
    cross_site.insert("sec-fetch-site", "cross-site".parse().unwrap());
    for headers in [&foreign_host, &cross_site] {
        let response = call(&local.app, Method::GET, &path, headers, None).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{headers:?}");
    }

    let response = call(&local.app, Method::GET, &path, &local.read_headers(), None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    let mut stream = response.into_body();
    let initial = stream.frame().await.unwrap().unwrap().into_data().unwrap();
    assert!(std::str::from_utf8(&initial).unwrap().contains("initial"));
    // Several recheck intervals pass with the token still allowed: the stream stays open.
    let logged = f.state.log.lock().unwrap().len();
    assert!(
        tokio::time::timeout(Duration::from_secs(3), stream.frame())
            .await
            .is_err(),
        "the stream ended while the token still had access"
    );
    // The rechecks reached GitHub, so staying open was not just a missing recheck.
    assert!(
        !github_since(&f, logged).is_empty(),
        "no recheck reached GitHub while the stream was open"
    );
    // The token loses the repository: the next recheck closes the stream.
    f.state.service_denied.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(frame) = stream.frame().await {
            frame.unwrap();
        }
    })
    .await
    .expect("a revoked local stream stayed open");
}
