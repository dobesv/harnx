// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{body, call, cookie, headers, mutation_headers, AuthFixture, MACHINE_KEY};
use axum::http::{header, HeaderMap, Method, StatusCode};
use chrono::Utc;
use harnx_review::{
    auth::{
        config::{AuthConfig, AuthPolicy, OAuthEndpoints, OAuthProvider},
        machine::MachineScope,
        Auth, AuthOptions,
    },
    http::AccessControl,
};
use serde_json::json;
use std::{sync::atomic::Ordering, time::Duration};
use url::Url;

#[tokio::test]
async fn fixed_callback_safe_return_and_secure_cookie_follow_public_base_not_proxy_headers() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let auth = f.auth().await;
    let app = f.app("a", auth).await;
    for value in [
        "https://evil.test/",
        "//evil.test/",
        "/outside",
        "/review/../outside",
        "/review\\evil",
        "/review/?x=1#fragment",
    ] {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("return_to", value)
            .finish();
        assert_eq!(
            call(
                &app,
                Method::GET,
                &format!("/review/auth/login?{query}"),
                &HeaderMap::new(),
                None
            )
            .await
            .status(),
            StatusCode::BAD_REQUEST
        );
    }
    let mut h = HeaderMap::new();
    h.insert(header::HOST, "evil.test".parse().unwrap());
    h.insert("x-forwarded-host", "evil.test".parse().unwrap());
    h.insert("x-forwarded-proto", "http".parse().unwrap());
    let response = call(&app, Method::GET, "/review/auth/login", &h, None).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let url = Url::parse(response.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    assert!(url.query_pairs().any(
        |(k, v)| k == "redirect_uri" && v == "https://review.example.test/review/auth/callback"
    ));
    assert!(response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .contains("; Secure"));
    assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
    let dev = Auth::open(
        f.config(),
        &f.js,
        f.github().await,
        Url::parse("http://localhost:8086/review/").unwrap(),
        AuthOptions {
            endpoints: OAuthEndpoints::loopback_fixture(f.origin.clone()).unwrap(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let dev_app = f.app("dev", dev).await;
    let response = call(
        &dev_app,
        Method::GET,
        "/review/auth/login",
        &HeaderMap::new(),
        None,
    )
    .await;
    assert!(!response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .contains("Secure"));
    assert!(Auth::open(
        f.config(),
        &f.js,
        f.github().await,
        Url::parse("http://public.example/review/").unwrap(),
        AuthOptions::default()
    )
    .await
    .is_err());
}

#[tokio::test]
async fn mutation_origin_csrf_logout_and_cookie_ambiguity_are_fail_closed() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let auth = f.auth().await;
    let (app, c, csrf) = f.signed_in_app("a", auth.clone()).await;
    let valid = mutation_headers(&c, &csrf);
    let mut cases = Vec::new();
    let mut h = valid.clone();
    h.remove(header::ORIGIN);
    cases.push(h);
    let mut h = valid.clone();
    h.insert(header::ORIGIN, "null".parse().unwrap());
    cases.push(h);
    let mut h = valid.clone();
    h.insert(header::ORIGIN, "https://evil.test".parse().unwrap());
    cases.push(h);
    let mut h = valid.clone();
    h.remove("x-csrf-token");
    cases.push(h);
    let mut h = valid.clone();
    h.insert("x-csrf-token", "wrong".parse().unwrap());
    cases.push(h);
    let mut h = valid.clone();
    h.append(
        header::ORIGIN,
        "https://review.example.test".parse().unwrap(),
    );
    cases.push(h);
    let mut h = valid.clone();
    h.append("x-csrf-token", csrf.parse().unwrap());
    cases.push(h);
    for h in cases {
        let response = call(&app, Method::POST, "/review/auth/logout", &h, None).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(response
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none());
    }
    assert_eq!(
        auth.browser_mutation_actor(&valid, &f.git.repo(), Some("main"))
            .await
            .unwrap()
            .actor
            .github_user_id,
        7
    );
    assert!(auth
        .browser_mutation_actor(&headers(&c), &f.git.repo(), None)
        .await
        .is_err());
    let mut duplicate = headers(&c);
    duplicate.append(header::COOKIE, c.parse().unwrap());
    assert_eq!(
        auth.browser_repository(&duplicate, &f.git.repo(), None)
            .await
            .unwrap_err()
            .status,
        StatusCode::UNAUTHORIZED
    );
    let response = call(&app, Method::GET, "/review/auth/logout", &valid, None).await;
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        call(&app, Method::POST, "/review/auth/logout", &valid, None)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        auth.browser_repository(&headers(&c), &f.git.repo(), None)
            .await
            .unwrap_err()
            .status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn callback_revokes_prior_session_cookie_but_not_other_devices() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let auth = f.auth().await;
    let a = f.app("a", auth.clone()).await;
    let auth_b = f.auth().await;
    let b = f.app("b", auth_b.clone()).await;
    let prior = f.login(&a, 7).await;
    let other_device = f.login(&a, 7).await;
    assert_ne!(prior, other_device);
    let repo = f.git.repo();
    assert_eq!(
        auth.browser_repository(&headers(&prior), &repo, None)
            .await
            .unwrap(),
        42
    );
    // Log in again from a browser that still sends its prior session cookie alongside the flow cookie.
    let started = f.start(&a, 7).await;
    let both = headers(&format!("{}; {prior}", started.cookie));
    let url = format!(
        "/review/auth/callback?state={}&code={}",
        started.state, started.state
    );
    let response = call(&b, Method::GET, &url, &both, None).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let fresh = cookie(&response, false);
    assert!(![prior.as_str(), other_device.as_str()].contains(&fresh.as_str()));
    // The prior session is revoked on every replica, for reads and for mutations.
    for (app, replica_auth) in [(&a, &auth), (&b, &auth_b)] {
        let response = call(
            app,
            Method::GET,
            "/review/api/auth/session",
            &headers(&prior),
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            replica_auth
                .browser_repository(&headers(&prior), &repo, None)
                .await
                .unwrap_err()
                .status,
            StatusCode::UNAUTHORIZED
        );
    }
    let csrf = AuthFixture::csrf(&b, &fresh).await;
    assert_eq!(
        auth.browser_mutation_actor(&mutation_headers(&fresh, &csrf), &repo, Some("main"))
            .await
            .unwrap()
            .actor
            .github_user_id,
        7
    );
    // Only the cookie presented at the callback is rotated; other devices stay signed in.
    assert_eq!(
        auth.browser_repository(&headers(&other_device), &repo, None)
            .await
            .unwrap(),
        42
    );
    assert_eq!(f.state.exchange_calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn revocation_and_nats_outage_do_not_reuse_previously_valid_authorization() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let auth = f.auth().await;
    let app = f.app("a", auth.clone()).await;
    let c = f.login(&app, 7).await;
    assert_eq!(
        auth.browser_repository(&headers(&c), &f.git.repo(), None)
            .await
            .unwrap(),
        42
    );
    f.state.user_revoked.store(true, Ordering::SeqCst);
    let error = auth
        .browser_repository(&headers(&c), &f.git.repo(), None)
        .await
        .unwrap_err();
    assert_eq!(error.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        call(
            &app,
            Method::GET,
            "/review/api/auth/session",
            &headers(&c),
            None
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    f.state.user_revoked.store(false, Ordering::SeqCst);
    // Removing the authority simulates a connected broker whose auth storage is unavailable.
    f.js.delete_key_value("harnx_review_browser_sessions")
        .await
        .unwrap();
    assert_eq!(
        auth.browser_repository(&headers(&c), &f.git.repo(), None)
            .await
            .unwrap_err()
            .status,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn machine_expiry_scope_config_and_immutable_name_reuse_are_denied() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let mut config = f.config();
    config.machines[0].expires_at = Utc::now() - chrono::Duration::seconds(1);
    let auth = Auth::open(
        config,
        &f.js,
        f.github().await,
        f.base.clone(),
        AuthOptions::default(),
    )
    .await
    .unwrap();
    let mut h = HeaderMap::new();
    h.insert(
        header::AUTHORIZATION,
        format!("Bearer {MACHINE_KEY}").parse().unwrap(),
    );
    assert_eq!(
        auth.machine_repository(&h, &f.git.repo(), 42, None, MachineScope::Read)
            .await
            .unwrap_err()
            .status,
        StatusCode::FORBIDDEN
    );
    let auth = f.auth().await;
    f.state.repo_id.store(43, Ordering::SeqCst);
    assert_eq!(
        auth.machine_repository(&h, &f.git.repo(), 42, None, MachineScope::Read)
            .await
            .unwrap_err()
            .status,
        StatusCode::FORBIDDEN
    );
    let mut config = f.config();
    config.machines[0].token_sha256 = MACHINE_KEY.into();
    assert!(config.validate().is_err());
    let mut config = f.config();
    config.machines[0].repo_ids.clear();
    assert!(config.validate().is_err());
    let mut config = f.config();
    config.machines[0].scopes.clear();
    assert!(config.validate().is_err());
    assert!(serde_json::from_value::<MachineScope>(json!("reviews:submit")).is_err());
    assert!(serde_json::from_value::<MachineScope>(json!("reviews:edit")).is_err());
}

#[tokio::test]
async fn startup_policy_mismatch_missing_secrets_and_invalid_config_fail() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let path = f.git.root.path().join("auth-config.json");
    tokio::fs::write(&path, json!({"keyring_file":f.config().keyring_file, "provider":"oauth-app", "client_id":"test-client-id", "client_secret_file":f.config().client_secret_file}).to_string()).await.unwrap();
    let config = AuthConfig::load(&path).await.unwrap();
    let auth = Auth::open(
        config,
        &f.js,
        f.github().await,
        f.base.clone(),
        AuthOptions::default(),
    )
    .await
    .unwrap();
    let app = f.app("a", auth).await;
    let response = call(
        &app,
        Method::GET,
        "/review/auth/login",
        &HeaderMap::new(),
        None,
    )
    .await;
    assert!(response.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .starts_with("https://github.com/login/oauth/authorize?"));
    let mut config = f.config();
    config.client_secret_file = f.git.root.path().join("missing");
    assert!(Auth::open(
        config,
        &f.js,
        f.github().await,
        f.base.clone(),
        AuthOptions::default()
    )
    .await
    .is_err());
    let policy = AuthPolicy {
        session_ttl: Duration::from_secs(0),
        ..Default::default()
    };
    assert!(policy.validate().is_err());
    let kv =
        f.js.get_key_value("harnx_review_oauth_flows")
            .await
            .unwrap();
    let mut stream = kv.stream.clone();
    let mut config = stream.info().await.unwrap().config.clone();
    config.max_age = Duration::from_secs(1200);
    f.js.update_stream(config).await.unwrap();
    assert!(Auth::open(
        f.config(),
        &f.js,
        f.github().await,
        f.base.clone(),
        AuthOptions::default()
    )
    .await
    .is_err());
}

#[tokio::test]
async fn immutable_id_gates_survive_rename_transfer_and_old_name_reuse() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let auth = f.auth().await;
    let (app, cookie, csrf) = f.signed_in_app("a", auth.clone()).await;
    drop(app);
    *f.state.canonical.lock().unwrap() = "new-owner/renamed".into();
    f.state.reused_name.store(true, Ordering::SeqCst);
    let h = headers(&cookie);
    assert_eq!(
        auth.browser_repository(&h, &f.git.repo(), None)
            .await
            .unwrap(),
        43
    );
    let grant = auth
        .browser_repository_id(&h, 42, Some("feature/name"))
        .await
        .unwrap();
    assert_eq!(grant.repository.id, 42);
    assert_eq!(grant.repository.name.owner, "new-owner");
    assert_eq!(
        auth.browser_mutation_id(&mutation_headers(&cookie, &csrf), 42, Some("feature/name"))
            .await
            .unwrap()
            .repository
            .id,
        42
    );
    let mut machine = HeaderMap::new();
    machine.insert(
        header::AUTHORIZATION,
        format!("Bearer {MACHINE_KEY}").parse().unwrap(),
    );
    let (actor, repo) = auth
        .machine_repository_id(&machine, 42, None, MachineScope::Read)
        .await
        .unwrap();
    assert_eq!(actor.principal, "review-bot");
    assert_eq!(repo.id, 42);
    f.state.user_denied.store(true, Ordering::SeqCst);
    assert_eq!(
        auth.browser_repository_id(&h, 42, None)
            .await
            .err()
            .unwrap()
            .status,
        StatusCode::FORBIDDEN
    );
    f.state.service_denied.store(true, Ordering::SeqCst);
    assert_eq!(
        auth.machine_repository_id(&machine, 42, None, MachineScope::Read)
            .await
            .unwrap_err()
            .status,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn oauth_app_non_expiring_token_and_callback_errors_are_bounded_and_sanitized() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    f.state.non_expiring.store(true, Ordering::SeqCst);
    let auth = f.auth().await;
    let app = f.app("a", auth.clone()).await;
    let cookie = f.login(&app, 7).await;
    let grant = auth
        .browser_repository_actor(&headers(&cookie), &f.git.repo(), None)
        .await
        .unwrap();
    assert!(grant.expires_at <= Utc::now() + chrono::Duration::days(7));
    for mode in 0..2 {
        f.state.exchange_error.store(mode == 0, Ordering::SeqCst);
        f.state.exchange_redirect.store(mode == 1, Ordering::SeqCst);
        let flow = f.start(&app, 7).await;
        let response = AuthFixture::finish(&app, &flow).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let text = body(response).await.to_string();
        assert!(!text.contains("provider-secret-marker"));
        assert_eq!(
            AuthFixture::finish(&app, &flow).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    let response = call(
        &app,
        Method::GET,
        "/review/auth/callback?state=a&state=b",
        &HeaderMap::new(),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .contains("Max-Age=0"));
}

#[tokio::test]
async fn legacy_nats_keys_in_the_auth_config_fail_with_a_targeted_error() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let path = f.git.root.path().join("auth-config.json");
    let config = f.config();
    for (key, value) in [
        ("nats_url", json!(f.nats_url())),
        ("nats_credentials_file", json!("/run/secrets/nats.creds")),
        ("nats_replicas", json!(3)),
    ] {
        let mut file = json!({
            "keyring_file": config.keyring_file, "provider": "oauth-app",
            "client_id": "test-client-id", "client_secret_file": config.client_secret_file,
        });
        file[key] = value;
        tokio::fs::write(&path, file.to_string()).await.unwrap();
        let error = match AuthConfig::load(&path).await {
            Ok(_) => panic!("{key} was accepted"),
            Err(error) => format!("{error:#}"),
        };
        assert_eq!(
            error,
            "NATS settings moved to HARNX_NATS_* environment variables; remove nats_* from the auth config",
            "{key}"
        );
    }
    // Other unknown keys keep the generic error.
    tokio::fs::write(&path, json!({"nats": true}).to_string())
        .await
        .unwrap();
    let error = match AuthConfig::load(&path).await {
        Ok(_) => panic!("unknown key was accepted"),
        Err(error) => format!("{error:#}"),
    };
    assert!(
        error.starts_with("invalid review auth configuration"),
        "{error}"
    );
}
