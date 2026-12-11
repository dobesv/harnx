// SPDX-License-Identifier: MIT OR Apache-2.0

use super::fixture::{machine_headers, selection, ReviewFixture};
use crate::nats_auth::fixture::{body, call};
use axum::{
    http::{Method, StatusCode},
    Router,
};
use harnx_review::{
    auth::{config::OAuthEndpoints, machine::MachineScope, Auth, AuthOptions},
    reviews::api::ReviewApi,
};
use serde_json::json;
use std::{collections::BTreeSet, sync::atomic::Ordering};

async fn scoped_app(f: &ReviewFixture, scope: MachineScope) -> Router {
    let mut config = f.auth.config();
    config.machines[0].scopes = BTreeSet::from([scope]);
    let auth = Auth::open(
        config,
        &f.auth.js,
        f.auth.github().await,
        f.auth.base.clone(),
        AuthOptions {
            policy: Default::default(),
            endpoints: OAuthEndpoints::loopback_fixture(f.auth.origin.clone()).unwrap(),
        },
    )
    .await
    .unwrap();
    ReviewApi {
        service: f.a.service.clone(),
        auth,
        store: f.a.store.clone(),
    }
    .protected_router()
}

#[tokio::test]
async fn read_reply_resolve_scopes_are_independent_and_return_no_shared_drafts() {
    let f = ReviewFixture::new().await;
    let (comparison, saved, generation) = f.saved_comment("submitted").await;
    f.submit(
        &f.a,
        &f.alice,
        &saved,
        selection(saved["review"]["comments"].as_array().unwrap()),
    )
    .await;
    f.comment(
        &f.a,
        &f.bob,
        &comparison,
        "never returned to machine mutation",
    )
    .await;
    let id = saved["review"]["comments"][0]["id"].as_str().unwrap();
    let reply = format!("{}/comments/{id}/replies", f.machine_path());
    let complete = format!("{}/comments/{id}/completed", f.machine_path());
    let headers = machine_headers();
    for scope in [
        MachineScope::Read,
        MachineScope::Reply,
        MachineScope::Resolve,
    ] {
        let app = scoped_app(&f, scope).await;
        let read = call(&app, Method::GET, &f.machine_path(), &headers, None).await;
        assert_eq!(read.status(), expected(scope == MachineScope::Read));
        let reply_version = if scope == MachineScope::Resolve { 2 } else { 1 };
        let result = call(&app,Method::POST,&reply,&headers,Some(json!({"generation":generation,"version":reply_version,"body":"reply without read scope"}))).await;
        assert_eq!(result.status(), expected(scope == MachineScope::Reply));
        if scope == MachineScope::Reply {
            assert_eq!(body(result).await, json!({"ok":true}));
        }
        let result = call(
            &app,
            Method::PUT,
            &complete,
            &headers,
            Some(json!({"generation":generation,"version":2,"completed":true})),
        )
        .await;
        assert_eq!(result.status(), expected(scope == MachineScope::Resolve));
        if scope == MachineScope::Resolve {
            assert_eq!(body(result).await, json!({"ok":true}));
        }
    }
    let machine = f.machine().await;
    assert_eq!(machine["comments"].as_array().unwrap().len(), 1);
    assert_eq!(machine["comments"][0]["completed"], true);
    assert_eq!(
        machine["comments"][0]["replies"][0]["author"]["kind"],
        "machine"
    );
    let browser = f.read(&f.b, &f.alice_b).await;
    assert_eq!(browser["review"]["comments"].as_array().unwrap().len(), 2);
    assert_eq!(browser["review"]["comments"][0], machine["comments"][0]);
}
fn expected(allowed: bool) -> StatusCode {
    if allowed {
        StatusCode::OK
    } else {
        StatusCode::FORBIDDEN
    }
}

#[tokio::test]
async fn machine_worktree_or_local_source_is_rejected_and_url_lookup_cannot_follow_name_reuse_outside_grant(
) {
    let f = ReviewFixture::new().await;
    for request in [
        json!({"repo":{"owner":"owner","name":"repo"},"head":"WORKTREE","source":"local"}),
        json!({"repo":{"owner":"owner","name":"repo"},"head":"main","source":"local"}),
    ] {
        assert_eq!(
            f.request(
                &f.a,
                Method::POST,
                "/review/api/machine/url",
                machine_headers(),
                Some(request)
            )
            .await
            .status(),
            StatusCode::BAD_REQUEST
        );
    }
    let query = format!(
        "{}?mapping=owner%2Frepo&fingerprint={}",
        f.machine_path(),
        "a".repeat(64)
    );
    assert_eq!(
        f.request(&f.b, Method::GET, &query, machine_headers(), None)
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    f.auth.state.repo_id.store(43, Ordering::SeqCst);
    let response = f
        .request(
            &f.a,
            Method::POST,
            "/review/api/machine/url",
            machine_headers(),
            Some(json!({"repo":{"owner":"owner","name":"repo"},"head":"main"})),
        )
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}
