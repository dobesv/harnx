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
            ..Default::default()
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
    let (comparison, saved, generation) = f.submitted_comment("submitted").await;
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
async fn machine_feedback_explicit_github_matches_default_and_preserves_query_validation() {
    let f = ReviewFixture::new().await;
    let (comparison, saved, generation) = f.saved_comment(&"é".repeat(7 * 1024)).await;
    f.submit(
        &f.a,
        &f.alice,
        &saved,
        selection(saved["review"]["comments"].as_array().unwrap()),
    )
    .await;
    f.comment(&f.b, &f.bob, &comparison, "private draft").await;
    let submitted = f.machine().await;
    assert_eq!(submitted["comments"], saved["review"]["comments"]);
    let path = f.machine_path();
    let explicit = f
        .json(
            &f.b,
            Method::GET,
            &format!("{path}?source=github"),
            machine_headers(),
            None,
        )
        .await;
    assert_eq!(explicit, submitted);

    let id = submitted["comments"][0]["id"].as_str().unwrap();
    let revision = submitted["revision"].as_u64().unwrap();
    let pins = format!("generation={generation}&revision={revision}&comment_id={id}");
    let page = f
        .json(
            &f.a,
            Method::GET,
            &format!("{path}?source=github&{pins}&byte_offset=0"),
            machine_headers(),
            None,
        )
        .await;
    assert_eq!(page["format"], "submitted_review_json");
    assert!(serde_json::to_vec(&page).unwrap().len() <= 32 * 1024);
    let mut recovered = page["text"].as_str().unwrap().to_owned();
    let mut next = Some(page["next_byte_offset"].as_u64().unwrap());
    while let Some(offset) = next {
        let continuation = f
            .json(
                &f.b,
                Method::GET,
                &format!("{path}?source=github&{pins}&byte_offset={offset}"),
                machine_headers(),
                None,
            )
            .await;
        assert!(serde_json::to_vec(&continuation).unwrap().len() <= 32 * 1024);
        assert_eq!(continuation["revision"], page["revision"]);
        recovered.push_str(continuation["text"].as_str().unwrap());
        next = continuation["next_byte_offset"].as_u64();
    }
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&recovered).unwrap(),
        submitted
    );

    for query in [
        "source=local",
        "source=worktree",
        "source=github&mapping=owner%2Frepo&fingerprint=abc",
        "source=github&unexpected=true",
        "source=github&revision=invalid",
        "source=github&byte_offset=-1",
        "source=github&byte_offset=1",
        "source=github&source=github",
    ] {
        let response = f
            .request(
                &f.a,
                Method::GET,
                &format!("{path}?{query}"),
                machine_headers(),
                None,
            )
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{query}");
    }
    let stale = f
        .request(
            &f.a,
            Method::GET,
            &format!(
                "{path}?source=github&generation={generation}&revision={}&byte_offset=1",
                revision + 1
            ),
            machine_headers(),
            None,
        )
        .await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(
        stale.json::<serde_json::Value>().await.unwrap()["error"],
        "feedback_changed"
    );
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
