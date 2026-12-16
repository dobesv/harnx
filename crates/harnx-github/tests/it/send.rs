// SPDX-License-Identifier: MIT OR Apache-2.0

//! The send boundary: conditional requests, redirects, body caps and the policy hook.

use crate::mock::{pat, reply, Mock, Recorder};
use axum::http::{Method, StatusCode};
use harnx_github::{
    Bucket, ClientOptions, Error, Github, GithubRequest, RepoContext, RequestOptions, WaitSource,
    DEFAULT_MAX_BODY_BYTES,
};
use std::sync::Arc;

const REPO: RepoContext<'static> = RepoContext::ByName {
    owner: "acme",
    name: "repo",
};

async fn get(
    github: &Github,
    path: &[&str],
    options: RequestOptions,
) -> harnx_github::Result<harnx_github::GithubResponse> {
    let credential = github.scoped_credential(REPO).await?;
    let mut request = GithubRequest::new(Method::GET, github.api_url(path));
    request.options = options;
    github.send_with(&credential, request).await
}

#[tokio::test]
async fn a_conditional_get_returns_not_modified_with_its_etag() {
    let mock = Mock::start(|hit| {
        assert_eq!(hit.headers["if-none-match"], "\"v1\"");
        assert_eq!(hit.headers["authorization"], "Bearer ghp_test");
        assert_eq!(hit.headers["accept"], "application/vnd.github+json");
        reply(StatusCode::NOT_MODIFIED, &[("etag", "\"v1\"")], "")
    })
    .await;
    let github = pat(mock.options("/"));
    let options = RequestOptions::if_none_match("\"v1\"").unwrap();
    let response = get(&github, &["repos", "acme", "repo", "pulls"], options)
        .await
        .unwrap();
    assert!(response.is_not_modified());
    assert_eq!(response.etag(), Some("\"v1\""));
    assert!(response.body.is_empty());
    assert_eq!(
        mock.paths(),
        ["/repos/acme/repo/pulls"],
        "no Location lookup"
    );
}

#[tokio::test]
async fn without_accept_not_modified_a_304_is_treated_as_a_redirect_as_before() {
    let mock = Mock::start(|_| reply(StatusCode::NOT_MODIFIED, &[], "")).await;
    let github = pat(mock.options("/"));
    let error = get(&github, &["x"], RequestOptions::default())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Upstream(_)), "{error:?}");
}

fn moved(hit: &crate::mock::Hit) -> axum::response::Response {
    match hit.path.as_str() {
        "/old" => reply(StatusCode::FOUND, &[("location", "/new")], ""),
        "/elsewhere" => reply(
            StatusCode::FOUND,
            &[("location", "http://example.invalid/new")],
            "",
        ),
        _ => reply(StatusCode::OK, &[("etag", "\"n\"")], "{}"),
    }
}

#[tokio::test]
async fn default_options_follow_get_redirects_within_the_api_origin() {
    let mock = Mock::start(moved).await;
    let github = pat(mock.options("/"));
    let response = get(&github, &["old"], RequestOptions::default())
        .await
        .unwrap();
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(response.url.path(), "/new");
    assert_eq!(mock.paths(), ["/old", "/new"]);
    let error = get(&github, &["elsewhere"], RequestOptions::default())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Upstream(_)), "{error:?}");
}

#[tokio::test]
async fn follow_redirects_false_makes_a_302_an_error() {
    let mock = Mock::start(moved).await;
    let github = pat(ClientOptions {
        follow_redirects: false,
        ..mock.options("/")
    });
    let error = get(&github, &["old"], RequestOptions::default())
        .await
        .unwrap_err();
    assert_eq!(
        error,
        Error::Redirect {
            status: StatusCode::FOUND
        }
    );
    // A request can override the client either way.
    let followed = get(
        &github,
        &["old"],
        RequestOptions {
            follow_redirects: Some(true),
            ..RequestOptions::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(followed.url.path(), "/new");
    let default = pat(mock.options("/"));
    let error = get(
        &default,
        &["old"],
        RequestOptions {
            follow_redirects: Some(false),
            ..RequestOptions::default()
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(error, Error::Redirect { .. }));
    assert_eq!(mock.paths(), ["/old", "/old", "/new", "/old"]);
}

#[tokio::test]
async fn bodies_over_the_cap_fail_and_the_default_cap_stays_one_mib() {
    let mock = Mock::start(|hit| {
        let size = match hit.path.as_str() {
            "/exact" => DEFAULT_MAX_BODY_BYTES,
            _ => DEFAULT_MAX_BODY_BYTES + 1,
        };
        reply(StatusCode::OK, &[], vec![b'x'; size])
    })
    .await;
    let github = pat(mock.options("/"));
    assert_eq!(DEFAULT_MAX_BODY_BYTES, 1024 * 1024);
    let exact = get(&github, &["exact"], RequestOptions::default())
        .await
        .unwrap();
    assert_eq!(exact.body.len(), DEFAULT_MAX_BODY_BYTES);
    let error = get(&github, &["over"], RequestOptions::default())
        .await
        .unwrap_err();
    assert_eq!(
        error,
        Error::BodyTooLarge {
            limit: DEFAULT_MAX_BODY_BYTES
        }
    );
    let raised = get(
        &github,
        &["over"],
        RequestOptions {
            max_body_bytes: Some(8 << 20),
            ..RequestOptions::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(raised.body.len(), DEFAULT_MAX_BODY_BYTES + 1);
    let lowered = get(
        &github,
        &["exact"],
        RequestOptions {
            max_body_bytes: Some(10),
            ..RequestOptions::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(lowered, Error::BodyTooLarge { limit: 10 });
}

#[tokio::test]
async fn the_policy_sees_bare_429s_and_body_classified_secondary_limits() {
    let mock = Mock::start(|hit| match hit.path.as_str() {
        "/bare" => reply(StatusCode::TOO_MANY_REQUESTS, &[], ""),
        "/secondary" => reply(
            StatusCode::FORBIDDEN,
            &[],
            r#"{"message":"You have exceeded a secondary rate limit."}"#,
        ),
        _ => reply(
            StatusCode::OK,
            &[
                ("x-ratelimit-remaining", "41"),
                ("x-ratelimit-reset", "1700000000"),
            ],
            "{}",
        ),
    })
    .await;
    let recorder = Arc::new(Recorder::default());
    let github = pat(ClientOptions {
        policy: recorder.clone(),
        ..mock.options("/")
    });
    for path in ["bare", "secondary"] {
        let error = get(&github, &[path], RequestOptions::default())
            .await
            .unwrap_err();
        let Error::RateLimited(throttle) = error else {
            panic!("{error:?}");
        };
        assert_eq!(throttle.retry_after_seconds, 60);
        assert_eq!(throttle.source, WaitSource::Default);
    }
    get(&github, &["ok"], RequestOptions::default())
        .await
        .unwrap();
    let seen = recorder.seen();
    let statuses: Vec<_> = seen.iter().map(|(_, r)| r.status).collect();
    assert_eq!(
        statuses,
        [
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::FORBIDDEN,
            StatusCode::OK
        ]
    );
    assert!(seen.iter().all(|(bucket, _)| *bucket == Bucket::Token));
    assert!(seen[0].1.throttle.is_some(), "bare 429");
    assert!(seen[1].1.throttle.is_some(), "secondary-limit 403 body");
    assert!(seen[2].1.throttle.is_none());
    assert_eq!(seen[2].1.rate.remaining, Some(41));
    assert_eq!(seen[2].1.rate.reset_at, Some(1_700_000_000));
}

#[tokio::test]
async fn a_paused_bucket_fails_before_sending() {
    let mock = Mock::start(|_| reply(StatusCode::OK, &[], "{}")).await;
    let recorder = Arc::new(Recorder::default());
    recorder.paused.lock().unwrap().push(Bucket::Token);
    let github = pat(ClientOptions {
        policy: recorder.clone(),
        ..mock.options("/")
    });
    let error = get(&github, &["x"], RequestOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            Error::Paused {
                bucket: Bucket::Token,
                ..
            }
        ),
        "{error:?}"
    );
    assert!(mock.hits().is_empty());
}
