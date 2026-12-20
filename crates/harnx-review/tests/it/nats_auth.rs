// SPDX-License-Identifier: MIT OR Apache-2.0

mod boundaries;
pub(crate) mod fixture;
mod process;
mod refresh;
mod throttle;
mod token_broker;

use crate::fixtures::{file, request};
use axum::http::{header, HeaderMap, Method, StatusCode};
use fixture::{
    body, call, cookie, headers, mutation_headers, AuthFixture, ACCESS_TOKEN, CLIENT_SECRET,
    MACHINE_KEY, REFRESH_TOKEN,
};
use harnx_credentials::{envelope, Keyring};
use harnx_nats_common::leader_reads;
use harnx_review::{
    auth::{
        config::{AuthPolicy, OAuthProvider},
        machine::MachineScope,
    },
    http::AccessControl,
};
use serde_json::Value;
use std::{sync::atomic::Ordering, time::Duration};

#[tokio::test]
async fn oauth_app_two_replicas_cookie_session_and_encrypted_records() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let auth_a = f.auth().await;
    let auth_b = f.auth().await;
    let a = f.app("a", auth_a).await;
    let b = f.app("b", auth_b).await;
    let started = f.start(&a, 7).await;
    let response = AuthFixture::finish(&b, &started).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    for v in response.headers().get_all(header::SET_COOKIE) {
        let v = v.to_str().unwrap();
        assert!(v.contains("HttpOnly; SameSite=Lax; Secure"));
        assert!(v.contains("Path=/review/"));
        assert!(!v.contains("Domain="));
    }
    let session_cookie = cookie(&response, false);
    assert!(session_cookie.starts_with("__Secure-harnx_review_"));
    assert!(response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .any(|v| v.to_str().unwrap().contains("_flow=;")));
    let csrf_a = AuthFixture::csrf(&a, &session_cookie).await;
    let csrf_b = AuthFixture::csrf(&b, &session_cookie).await;
    assert_eq!(csrf_a, csrf_b);
    let response = AuthFixture::finish(&a, &started).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(f.state.exchange_calls.load(Ordering::SeqCst), 1);
    assert_encrypted_records(&f, &started.state, &session_cookie).await;
    let other_device = f.login(&a, 7).await;
    assert_ne!(other_device, session_cookie);
    assert_eq!(
        AuthFixture::csrf(&a, &other_device).await.len(),
        csrf_a.len()
    );
}

async fn assert_encrypted_records(f: &AuthFixture, state: &str, session_cookie: &str) {
    use futures_util::TryStreamExt;
    let key_bytes = tokio::fs::read(f.config().keyring_file).await.unwrap();
    let keys = Keyring::from_json(&key_bytes).unwrap();
    for name in ["harnx_review_oauth_flows", "harnx_review_browser_sessions"] {
        let kv = f.js.get_key_value(name).await.unwrap();
        let names: Vec<_> = kv.keys().await.unwrap().try_collect().await.unwrap();
        assert!(!names.is_empty());
        for key in names {
            let bytes = leader_reads::get(&kv, &key).await.unwrap().unwrap();
            let encrypted = String::from_utf8(bytes.to_vec()).unwrap();
            for secret in [
                ACCESS_TOKEN,
                REFRESH_TOKEN,
                CLIENT_SECRET,
                state,
                session_cookie.split('=').nth(1).unwrap(),
            ] {
                assert!(!encrypted.contains(secret));
            }
            let _: Value = envelope::open(&keys, name, &key, &bytes).unwrap();
            assert!(envelope::open::<Value>(&keys, name, "another.key", &bytes).is_err());
            assert!(envelope::open::<Value>(&keys, "another_bucket", &key, &bytes).is_err());
        }
    }
}

#[tokio::test]
async fn app_user_with_app_backend_contents_and_immutable_actor() {
    let f = AuthFixture::new(OAuthProvider::GithubApp).await;
    let auth = f.auth().await;
    let app = f.app("app", auth.clone()).await;
    let c = f.login(&app, 7).await;
    let mut h = headers(&c);
    h.insert("x-github-user-id", "999".parse().unwrap());
    h.insert("x-user", "admin".parse().unwrap());
    let grant = auth
        .browser_repository_actor(&h, &f.git.repo(), Some("feature/name"))
        .await
        .unwrap();
    assert_eq!(grant.actor.github_user_id, 7);
    assert_eq!(grant.repository.id, 42);
    assert_eq!(
        harnx_review::auth::Auth::stream_recheck_interval(),
        Duration::from_secs(30)
    );
    assert_eq!(f.state.installation_calls.load(Ordering::SeqCst), 1);
    let requests = f.state.requests.lock().unwrap();
    assert!(requests
        .iter()
        .any(|(_, token)| token.starts_with(ACCESS_TOKEN)));
    assert!(requests
        .iter()
        .any(|(_, token)| token == crate::fixtures::TOKEN));
}

#[tokio::test]
async fn callback_state_requires_initiating_cookie_and_single_use_claim() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let a = f.app("a", f.auth().await).await;
    let b = f.app("b", f.auth().await).await;
    let victim = f.start(&a, 7).await;
    let attacker = f.start(&b, 8).await;
    let url = format!(
        "/review/auth/callback?state={}&code={}",
        victim.state, victim.state
    );
    for h in [HeaderMap::new(), headers(&attacker.cookie)] {
        let response = call(&b, Method::GET, &url, &h, None).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    assert_eq!(f.state.exchange_calls.load(Ordering::SeqCst), 0);
    let (left, right) = tokio::join!(
        AuthFixture::finish(&a, &victim),
        AuthFixture::finish(&b, &victim)
    );
    let mut statuses = [left.status().as_u16(), right.status().as_u16()];
    statuses.sort_unstable();
    assert!(statuses == [303, 401] || statuses == [303, 409]);
    assert_eq!(f.state.exchange_calls.load(Ordering::SeqCst), 1);
    let own = AuthFixture::finish(&b, &attacker).await;
    assert_eq!(own.status(), StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn callback_denial_consumes_flow_and_expiry_rejects() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let auth = f
        .auth_policy(AuthPolicy {
            flow_ttl: Duration::from_secs(1),
            session_ttl: Duration::from_secs(60),
        })
        .await;
    let a = f.app("a", auth).await;
    let start = f.start(&a, 7).await;
    let response = call(
        &a,
        Method::GET,
        &format!(
            "/review/auth/callback?state={}&error=access_denied",
            start.state
        ),
        &headers(&start.cookie),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .contains("Max-Age=0"));
    assert_eq!(
        AuthFixture::finish(&a, &start).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let expired = f.start(&a, 7).await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        AuthFixture::finish(&a, &expired).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(f.state.exchange_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn cached_content_still_requires_user_and_service_contents_and_repository_id() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let auth = f.auth().await;
    let (a, c, csrf) = f.signed_in_app("a", auth.clone()).await;
    let h = mutation_headers(&c, &csrf);
    let request = serde_json::to_value(request(&f.git)).unwrap();
    let response = call(
        &a,
        Method::POST,
        "/review/api/compare",
        &h,
        Some(request.clone()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let comparison: harnx_review::model::Comparison =
        serde_json::from_value(body(response).await).unwrap();
    let file = serde_json::to_value(file(&comparison, "edit.txt")).unwrap();
    let snapshot = serde_json::to_value(&comparison.snapshot).unwrap();
    let paths = [
        ("/review/api/compare", request),
        ("/review/api/file", file),
        ("/review/api/snapshot", snapshot),
    ];
    f.state.user_denied.store(true, Ordering::SeqCst);
    for (path, value) in &paths {
        assert_eq!(
            call(&a, Method::POST, path, &h, Some(value.clone()))
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    f.state.user_denied.store(false, Ordering::SeqCst);
    f.state.service_denied.store(true, Ordering::SeqCst);
    for (path, value) in &paths {
        assert_eq!(
            call(&a, Method::POST, path, &h, Some(value.clone()))
                .await
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    f.state.service_denied.store(false, Ordering::SeqCst);
    f.state.outage.store(true, Ordering::SeqCst);
    assert_eq!(
        call(&a, Method::POST, paths[1].0, &h, Some(paths[1].1.clone()))
            .await
            .status(),
        StatusCode::BAD_GATEWAY
    );
    f.state.outage.store(false, Ordering::SeqCst);
    f.state.repo_id.store(43, Ordering::SeqCst);
    assert_eq!(
        call(&a, Method::POST, paths[1].0, &h, Some(paths[1].1.clone()))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    f.state.repo_id.store(42, Ordering::SeqCst);
    f.state.mismatch_id.store(true, Ordering::SeqCst);
    assert_eq!(
        auth.browser_repository(&headers(&c), &f.git.repo(), None)
            .await
            .unwrap_err()
            .status,
        StatusCode::FORBIDDEN
    );
    f.state.mismatch_id.store(false, Ordering::SeqCst);
    *f.state.canonical.lock().unwrap() = "new-owner/renamed".into();
    let grant = auth
        .browser_repository_actor(&headers(&c), &f.git.repo(), None)
        .await
        .unwrap();
    assert_eq!(grant.repository.id, 42);
    assert_eq!(grant.repository.name.owner, "new-owner");
}

#[tokio::test]
async fn retained_ref_fallback_and_empty_repo_require_contents_probe() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let auth = f.auth().await;
    let a = f.app("a", auth.clone()).await;
    let c = f.login(&a, 7).await;
    f.state.missing_ref.store(true, Ordering::SeqCst);
    assert_eq!(
        auth.browser_repository(&headers(&c), &f.git.repo(), Some(&"b".repeat(40)))
            .await
            .unwrap(),
        42
    );
    let requests = f.state.requests.lock().unwrap().clone();
    assert_eq!(
        requests
            .iter()
            .filter(|(url, _)| url.ends_with("/main"))
            .count(),
        2
    );
    f.state.empty.store(true, Ordering::SeqCst);
    assert_eq!(
        auth.browser_repository(&headers(&c), &f.git.repo(), None)
            .await
            .unwrap_err()
            .code,
        "empty_repository"
    );
}

#[tokio::test]
async fn machine_grants_are_hashed_scoped_and_not_browser_or_actor_identity() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let auth = f.auth().await;
    let a = f.app("a", auth.clone()).await;
    let mut h = HeaderMap::new();
    h.insert(
        header::AUTHORIZATION,
        format!("Bearer {MACHINE_KEY}").parse().unwrap(),
    );
    h.insert("x-user", "impersonate-human".parse().unwrap());
    let (actor, repo) = auth
        .machine_repository(
            &h,
            &f.git.repo(),
            42,
            Some("feature/name"),
            MachineScope::Read,
        )
        .await
        .unwrap();
    assert_eq!(actor.principal, "review-bot");
    assert_eq!(repo.id, 42);
    assert!(auth
        .machine_repository(&h, &f.git.repo(), 42, None, MachineScope::Reply)
        .await
        .is_ok());
    for (id, scope) in [(43, MachineScope::Read), (42, MachineScope::Resolve)] {
        assert_eq!(
            auth.machine_repository(&h, &f.git.repo(), id, None, scope)
                .await
                .unwrap_err()
                .status,
            StatusCode::FORBIDDEN
        );
    }
    for path in [
        "/review/api/compare?owner=owner&repo=repo&head=main",
        "/review/api/file?locator=%7B%7D",
        "/review/api/auth/session",
    ] {
        let response = call(&a, Method::GET, path, &h, None).await;
        assert!(!response.status().is_success());
        assert!(!response.status().is_redirection());
    }
    assert_eq!(
        auth.browser_repository(&h, &f.git.repo(), None)
            .await
            .unwrap_err()
            .status,
        StatusCode::UNAUTHORIZED
    );
    let c = f.login(&a, 7).await;
    assert_eq!(
        auth.machine_repository(&headers(&c), &f.git.repo(), 42, None, MachineScope::Read)
            .await
            .unwrap_err()
            .status,
        StatusCode::UNAUTHORIZED
    );
    h.insert(header::COOKIE, c.parse().unwrap());
    assert_eq!(
        auth.machine_repository(&h, &f.git.repo(), 42, None, MachineScope::Read)
            .await
            .unwrap_err()
            .status,
        StatusCode::UNAUTHORIZED
    );
    h.remove(header::COOKIE);
    f.state.service_denied.store(true, Ordering::SeqCst);
    assert_eq!(
        auth.machine_repository(&h, &f.git.repo(), 42, None, MachineScope::Read)
            .await
            .unwrap_err()
            .status,
        StatusCode::FORBIDDEN
    );
}
