// SPDX-License-Identifier: MIT OR Apache-2.0

//! Status and security-header snapshots for every route family in both modes.
//!
//! Each case renders as one line so a table of expectations shows the whole
//! review listener's behaviour at a glance, including early rejections.

use crate::nats_auth::fixture::call;
use crate::nats_reviews::fixture::ReviewFixture;
use axum::{
    http::{HeaderMap, Method},
    Router,
};

/// Headers every review-listener response carries, early rejections included.
pub const HEADERS: &str = " cache=no-store referrer=no-referrer frame=DENY nosniff=nosniff";

/// One request to snapshot: label, method, path and headers.
pub struct Case<'a> {
    pub label: &'a str,
    pub method: Method,
    pub path: String,
    pub headers: HeaderMap,
}

impl<'a> Case<'a> {
    pub fn new(
        label: &'a str,
        method: Method,
        path: impl Into<String>,
        headers: &HeaderMap,
    ) -> Self {
        Self {
            label,
            method,
            path: path.into(),
            headers: headers.clone(),
        }
    }
}

/// Sends every case and renders `label status cache referrer frame nosniff` lines.
pub async fn snapshot(app: &Router, cases: Vec<Case<'_>>) -> String {
    let mut lines = Vec::new();
    for case in cases {
        let body = (case.method != Method::GET).then(|| serde_json::json!({}));
        let response = call(app, case.method, &case.path, &case.headers, body).await;
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .map_or("-", |v| v.to_str().unwrap())
                .to_owned()
        };
        lines.push(format!(
            "{} {} cache={} referrer={} frame={} nosniff={}",
            case.label,
            response.status().as_u16(),
            header("cache-control"),
            header("referrer-policy"),
            header("x-frame-options"),
            header("x-content-type-options"),
        ));
    }
    lines.join("\n")
}

#[tokio::test]
async fn oauth_routes_share_one_header_policy() {
    let f = ReviewFixture::new().await;
    let anonymous = HeaderMap::new();
    let read = f.alice.read();
    let write = f.alice.write();
    let mut no_csrf = f.alice.write();
    no_csrf.remove("x-csrf-token");
    let review = f.path();
    let compare =
        "/review/api/compare?owner=owner&repo=repo&base=main&head=feature%2Fname".to_owned();
    let cases = vec![
        Case::new("healthz", Method::GET, "/review/healthz", &anonymous),
        Case::new("index", Method::GET, "/review/", &anonymous),
        Case::new("config", Method::GET, "/review/api/config", &anonymous),
        Case::new(
            "session-anon",
            Method::GET,
            "/review/api/auth/session",
            &anonymous,
        ),
        Case::new("session", Method::GET, "/review/api/auth/session", &read),
        Case::new("compare-anon", Method::GET, compare.clone(), &anonymous),
        Case::new("compare", Method::GET, compare.clone(), &read),
        Case::new("viewed", Method::GET, format!("{review}/viewed"), &read),
        Case::new(
            "open-no-csrf",
            Method::POST,
            "/review/api/reviews/open",
            &no_csrf,
        ),
        Case::new(
            "open-anon",
            Method::POST,
            "/review/api/reviews/open",
            &anonymous,
        ),
        Case::new("login", Method::GET, "/review/auth/login", &anonymous),
        Case::new(
            "logout-no-csrf",
            Method::POST,
            "/review/auth/logout",
            &no_csrf,
        ),
        Case::new("logout", Method::POST, "/review/auth/logout", &write),
    ];
    let actual = snapshot(&f.a.app, cases).await;
    let expected = [
        "healthz 200",
        "index 200",
        "config 200",
        "session-anon 401",
        "session 200",
        "compare-anon 401",
        "compare 200",
        "viewed 400",
        "open-no-csrf 403",
        "open-anon 403",
        "login 303",
        "logout-no-csrf 403",
        "logout 204",
    ]
    .map(|line| format!("{line}{HEADERS}"))
    .join("\n");
    assert_eq!(actual, expected);
}
