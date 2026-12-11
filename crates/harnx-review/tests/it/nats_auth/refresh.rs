// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{call, headers, mutation_headers, AuthFixture};
use axum::http::{header, Method, StatusCode};
use chrono::Utc;
use futures_util::TryStreamExt;
use harnx_credentials::{envelope, Keyring};
use harnx_nats_common::leader_reads;
use harnx_review::{auth::config::OAuthProvider, http::AccessControl};
use serde_json::{json, Value};
use std::{
    sync::{atomic::Ordering, Arc},
    time::Duration,
};

async fn alter_session(f: &AuthFixture, cookie: &str, change: impl Fn(&mut Value)) {
    let kv =
        f.js.get_key_value("harnx_review_browser_sessions")
            .await
            .unwrap();
    let bytes = tokio::fs::read(f.config().keyring_file).await.unwrap();
    let keys = Keyring::from_json(&bytes).unwrap();
    let names: Vec<String> = kv.keys().await.unwrap().try_collect().await.unwrap();
    let suffix = super::fixture::hash(cookie.split('=').nth(1).unwrap());
    let name = names.into_iter().find(|k| k.ends_with(&suffix)).unwrap();
    let entry = leader_reads::entry(&kv, &name).await.unwrap().unwrap();
    let mut value: Value = envelope::open(&keys, &kv.name, &name, &entry.value).unwrap();
    change(&mut value);
    let bytes = envelope::seal(&keys, &kv.name, &name, &value).unwrap();
    kv.update(&name, bytes.into(), entry.revision)
        .await
        .unwrap();
}
async fn expire_access(f: &AuthFixture, cookie: &str) {
    alter_session(f, cookie, |v| {
        v["status"]["tokens"]["access_expires"] = json!(Utc::now() - chrono::Duration::seconds(1))
    })
    .await;
}

#[tokio::test]
async fn two_replicas_coordinate_one_rotating_refresh_and_observe_new_tokens() {
    let f = AuthFixture::new(OAuthProvider::GithubApp).await;
    let auth_a = f.auth().await;
    let auth_b = f.auth().await;
    let a = f.app("a", auth_a.clone()).await;
    let b = f.app("b", auth_b.clone()).await;
    let cookie = f.login(&a, 7).await;
    expire_access(&f, &cookie).await;
    f.state.hold_refresh.store(true, Ordering::SeqCst);
    let barrier = Arc::new(tokio::sync::Barrier::new(3));
    let tasks: Vec<_> = [auth_a, auth_b]
        .into_iter()
        .map(|auth| {
            let barrier = barrier.clone();
            let h = headers(&cookie);
            let repo = f.git.repo();
            tokio::spawn(async move {
                barrier.wait().await;
                auth.browser_repository(&h, &repo, Some("feature/name"))
                    .await
            })
        })
        .collect();
    barrier.wait().await;
    tokio::time::timeout(Duration::from_secs(30), f.state.entered.notified())
        .await
        .unwrap();
    assert!(tasks.iter().all(|task| !task.is_finished()));
    assert_eq!(f.state.refresh_calls.load(Ordering::SeqCst), 1);
    f.state.release.notify_one();
    for task in tasks {
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(30), task)
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
            42
        );
    }
    assert_eq!(
        AuthFixture::csrf(&a, &cookie).await,
        AuthFixture::csrf(&b, &cookie).await
    );
    assert_eq!(f.state.refresh_calls.load(Ordering::SeqCst), 1);
    assert!(f
        .state
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, token)| token.starts_with(super::fixture::ACCESS_TOKEN))
        .all(|(_, token)| token.ends_with("-7-1")));
}

#[tokio::test]
async fn logout_fences_an_inflight_refresh_on_other_replica() {
    let f = AuthFixture::new(OAuthProvider::GithubApp).await;
    let auth = f.auth().await;
    let a = f.app("a", auth.clone()).await;
    let b = f.app("b", f.auth().await).await;
    let cookie = f.login(&a, 7).await;
    let csrf = AuthFixture::csrf(&a, &cookie).await;
    expire_access(&f, &cookie).await;
    f.state.hold_refresh.store(true, Ordering::SeqCst);
    let h = headers(&cookie);
    let repo = f.git.repo();
    let refresh = tokio::spawn(async move { auth.browser_repository(&h, &repo, None).await });
    tokio::time::timeout(Duration::from_secs(30), f.state.entered.notified())
        .await
        .unwrap();
    let response = call(
        &b,
        Method::POST,
        "/review/auth/logout",
        &mutation_headers(&cookie, &csrf),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .contains("Max-Age=0"));
    f.state.release.notify_one();
    assert!(refresh.await.unwrap().is_err());
    for app in [&a, &b] {
        assert_eq!(
            call(
                app,
                Method::GET,
                "/review/api/auth/session",
                &headers(&cookie),
                None
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );
    }
}

#[tokio::test]
async fn ambiguous_interrupted_refresh_is_never_replayed_after_lease_expiry() {
    let f = AuthFixture::new(OAuthProvider::GithubApp).await;
    let auth = f.auth().await;
    let a = f.app("a", auth.clone()).await;
    let auth_b = f.auth().await;
    let cookie = f.login(&a, 7).await;
    expire_access(&f, &cookie).await;
    f.state.hold_refresh.store(true, Ordering::SeqCst);
    let h = headers(&cookie);
    let repo = f.git.repo();
    let refresh = tokio::spawn(async move { auth.browser_repository(&h, &repo, None).await });
    tokio::time::timeout(Duration::from_secs(30), f.state.entered.notified())
        .await
        .unwrap();
    refresh.abort();
    let _ = refresh.await;
    alter_session(&f, &cookie, |v| {
        v["status"]["until"] = json!(Utc::now() - chrono::Duration::seconds(1))
    })
    .await;
    let error = auth_b
        .browser_repository(&headers(&cookie), &f.git.repo(), None)
        .await
        .unwrap_err();
    assert_eq!(error.status, StatusCode::UNAUTHORIZED);
    assert_eq!(f.state.refresh_calls.load(Ordering::SeqCst), 1);
    f.state.release.notify_one();
}

#[tokio::test]
async fn refresh_failure_redirect_or_changed_user_requires_login_without_retry() {
    let f = AuthFixture::new(OAuthProvider::GithubApp).await;
    let auth = f.auth().await;
    let a = f.app("a", auth.clone()).await;
    for mode in 0..3 {
        let cookie = f.login(&a, 7).await;
        expire_access(&f, &cookie).await;
        f.state.refresh_error.store(mode == 0, Ordering::SeqCst);
        f.state.refresh_redirect.store(mode == 1, Ordering::SeqCst);
        f.state
            .refresh_wrong_user
            .store(mode == 2, Ordering::SeqCst);
        let before = f.state.refresh_calls.load(Ordering::SeqCst);
        let error = auth
            .browser_repository(&headers(&cookie), &f.git.repo(), None)
            .await
            .unwrap_err();
        assert_eq!(error.status, StatusCode::UNAUTHORIZED);
        assert!(!error.to_string().contains("secret-provider-body-marker"));
        assert_eq!(
            auth.browser_repository(&headers(&cookie), &f.git.repo(), None)
                .await
                .unwrap_err()
                .status,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(f.state.refresh_calls.load(Ordering::SeqCst), before + 1);
    }
}

#[tokio::test]
async fn token_and_absolute_session_expiry_fail_closed_without_refresh_material() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let auth = f.auth().await;
    let a = f.app("a", auth.clone()).await;
    let cookie = f.login(&a, 7).await;
    alter_session(&f, &cookie, |v| {
        v["status"]["tokens"]["access_expires"] = json!(Utc::now() - chrono::Duration::seconds(1));
        v["status"]["tokens"]["refresh"] = Value::Null;
    })
    .await;
    assert_eq!(
        auth.browser_repository(&headers(&cookie), &f.git.repo(), None)
            .await
            .unwrap_err()
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(f.state.refresh_calls.load(Ordering::SeqCst), 0);
    let cookie = f.login(&a, 7).await;
    alter_session(&f, &cookie, |v| {
        v["expires"] = json!(Utc::now() - chrono::Duration::seconds(1))
    })
    .await;
    assert_eq!(
        auth.browser_repository(&headers(&cookie), &f.git.repo(), None)
            .await
            .unwrap_err()
            .status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn held_refresh_request_deadline_requires_login_and_never_retries_rotating_token() {
    let f = AuthFixture::new(OAuthProvider::GithubApp).await;
    let auth = f.auth().await;
    let app = f.app("a", auth.clone()).await;
    let cookie = f.login(&app, 7).await;
    expire_access(&f, &cookie).await;
    f.state.hold_refresh.store(true, Ordering::SeqCst);
    let h = headers(&cookie);
    let repo = f.git.repo();
    let a = auth.clone();
    let refresh = tokio::spawn(async move { a.browser_repository(&h, &repo, None).await });
    tokio::time::timeout(Duration::from_secs(30), f.state.entered.notified())
        .await
        .unwrap();
    let error = tokio::time::timeout(Duration::from_secs(60), refresh)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(error.status, StatusCode::UNAUTHORIZED);
    f.state.release.notify_one();
    assert_eq!(
        auth.browser_repository(&headers(&cookie), &f.git.repo(), None)
            .await
            .unwrap_err()
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(f.state.refresh_calls.load(Ordering::SeqCst), 1);
}
