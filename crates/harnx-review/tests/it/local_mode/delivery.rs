// SPDX-License-Identifier: MIT OR Apache-2.0

//! Submit delivery into real harnx sessions on the fixture's NATS.

mod plan;

use super::{
    review_path,
    tools::{linked_head, Harness, RETENTION},
    COMPARE,
};
use crate::nats_auth::fixture::AuthFixture;
use axum::http::{Method, StatusCode};
use futures_util::StreamExt;
use harnx_core::session::SessionLogEntry;
use harnx_review::{
    auth::config::OAuthProvider,
    reviews::registrations::{Registrations, Route},
};
use harnx_runtime::{
    config::LOCAL_CLUSTER_KEY, nats_session_log::NatsSessionLog,
    nats_session_metadata::SessionMetadataStore, SessionActivationRoute,
};
use serde_json::{json, Value};
use std::time::Duration;

const LOCAL_WORKER: &str = "local-delivery-test";
const CLUSTER_WORKER: &str = "worker-a";
/// A storage key with no session behind it. Sorts first, so delivery reaches it before any real
/// session and must carry on past it.
const MISSING: &str = "0000000000000000000000000000000000000000000000000000000000000000";

async fn session(h: &Harness, cluster: &str, route: SessionActivationRoute) -> String {
    h.session(cluster, route).await
}

fn local_route() -> SessionActivationRoute {
    SessionActivationRoute::WorkerTargeted {
        session_scope: LOCAL_CLUSTER_KEY.into(),
        worker_id: LOCAL_WORKER.into(),
    }
}

/// The user prompts in a session's log, as `(id, text)`.
async fn prompts(h: &Harness, storage_key: &str) -> Vec<(Option<String>, String)> {
    NatsSessionLog::new(h.js.clone(), storage_key)
        .load_events_latest_async()
        .await
        .unwrap()
        .into_iter()
        .filter_map(|(_, entry)| match entry {
            SessionLogEntry::Message {
                id, role, content, ..
            } if role.is_user() => Some((id, content.to_text())),
            _ => None,
        })
        .collect()
}

/// Waits until the session has `count` review prompts and returns them.
async fn delivered(h: &Harness, storage_key: &str, count: usize) -> Vec<(Option<String>, String)> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let found: Vec<_> = prompts(h, storage_key)
            .await
            .into_iter()
            .filter(|(id, _)| id.as_deref().is_some_and(|id| id.starts_with("review-v1-")))
            .collect();
        if found.len() >= count {
            return found;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "session {storage_key} got {} review prompt(s), expected {count}",
            found.len()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Resubmits the current review with `selected`, returning the response.
async fn resubmit(h: &Harness, selected: Value) -> Value {
    let (_, comparison) = h.local.get(COMPARE).await;
    let (status, review) = h.local.get(&review_path(&comparison, "")).await;
    assert_eq!(status, StatusCode::OK, "{review}");
    let (status, body) = h
        .local
        .send(
            Method::POST,
            &review_path(&comparison, "/submit"),
            &h.local.write_headers(),
            json!({
                "generation": review["review"]["generation"],
                "expected_revision": review["revision"],
                "selected": selected,
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[tokio::test]
async fn submit_prompts_a_linked_local_session_once_per_change() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let h = Harness::new(&f, None).await;
    let key = session(&h, LOCAL_CLUSTER_KEY, local_route()).await;
    h.lease(&key, LOCAL_WORKER).await;
    let linked = h.link(&key).await.unwrap();
    let mut targeted = h
        .client
        .subscribe(format!(
            "session_scope.{LOCAL_CLUSTER_KEY}.workers.{LOCAL_WORKER}.sessions.notify"
        ))
        .await
        .unwrap();
    let mut shared = h
        .client
        .subscribe(format!("cluster.{LOCAL_CLUSTER_KEY}.sessions.notify"))
        .await
        .unwrap();

    let (comment, version) = h.comment(true).await;
    let prompts = delivered(&h, &key, 1).await;
    let (_, text) = &prompts[0];
    let head_sha = linked["head_sha"].as_str().unwrap();
    assert!(
        text.starts_with(&format!("Review submitted for owner/repo @ {head_sha}\n")),
        "{text}"
    );
    // The URL points at this instance, as `reviews_link` returned it.
    assert!(text.contains(linked["url"].as_str().unwrap()), "{text}");
    for expected in [
        format!("comment_id: {comment}"),
        format!("version: {version}"),
        format!("generation: {}", linked["generation"].as_str().unwrap()),
        format!("repo_id: {}", linked["repo"]["id"]),
        "please fix".to_owned(),
        "reviews_reply".to_owned(),
        "reviews_resolve".to_owned(),
    ] {
        assert!(text.contains(&expected), "missing {expected:?} in {text}");
    }
    let woken = tokio::time::timeout(Duration::from_secs(10), targeted.next())
        .await
        .expect("the local worker's notify subject was published")
        .unwrap();
    assert!(String::from_utf8_lossy(&woken.payload).contains(&key));
    assert!(
        tokio::time::timeout(Duration::from_millis(300), shared.next())
            .await
            .is_err(),
        "a local session must not be woken on the shared cluster subject"
    );

    // Submitting the same selection again writes nothing and prompts nobody. Were it delivered,
    // the unchanged revision would reuse the admission id and the log would still hold one row.
    resubmit(&h, json!([{"id": comment, "content_version": 1}])).await;
    // An approval (empty selection) is a change and is delivered.
    resubmit(&h, json!([])).await;
    delivered(&h, &key, 2).await;
    // Give a stray third delivery time to land before counting.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let prompts = delivered(&h, &key, 2).await;
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    assert!(
        prompts[1]
            .1
            .contains("Review submitted with no comments (approved)"),
        "{}",
        prompts[1].1
    );
    assert_ne!(prompts[0].0, prompts[1].0);
}

#[tokio::test]
async fn submit_wakes_cluster_sessions_on_the_session_cluster() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let h = Harness::new(&f, Some("east")).await;
    let key = session(&h, "east", SessionActivationRoute::ClusterShared).await;
    h.lease(&key, CLUSTER_WORKER).await;
    h.link(&key).await.unwrap();
    let mut shared = h
        .client
        .subscribe("cluster.east.sessions.notify")
        .await
        .unwrap();

    h.comment(true).await;
    delivered(&h, &key, 1).await;
    let woken = tokio::time::timeout(Duration::from_secs(10), shared.next())
        .await
        .expect("the session cluster's notify subject was published")
        .unwrap();
    assert!(String::from_utf8_lossy(&woken.payload).contains(&key));
}

#[tokio::test]
async fn unlinked_stale_missing_recreated_and_unwakeable_sessions_do_not_stop_delivery() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let h = Harness::new(&f, None).await;
    // Delivery walks rows in key order. The live recipient sorts last, so by the time it has
    // the prompt every other row has been handled: delivery carried on past the unwakeable
    // failure, and the checks below that the others got nothing can't run too early.
    let mut keys = [
        session(&h, LOCAL_CLUSTER_KEY, local_route()).await,
        session(&h, LOCAL_CLUSTER_KEY, local_route()).await,
        session(&h, LOCAL_CLUSTER_KEY, local_route()).await,
        session(&h, LOCAL_CLUSTER_KEY, local_route()).await,
    ];
    keys.sort();
    let [unwakeable_key, stale_key, recreated_key, linked_key] = keys;
    let unlinked_key = session(&h, LOCAL_CLUSTER_KEY, local_route()).await;
    for key in [&linked_key, &stale_key, &unwakeable_key, &recreated_key] {
        h.lease(key, LOCAL_WORKER).await;
    }
    let linked = h.link(&stale_key).await.unwrap();
    h.link(&linked_key).await.unwrap();
    h.link(&unwakeable_key).await.unwrap();
    h.link(&recreated_key).await.unwrap();
    // A row from an earlier generation of the review.
    h.put_stale(&linked, &stale_key, "earlier").await;
    let registrations = Registrations::open(&h.js, 1, RETENTION).await.unwrap();
    let (repo_id, head_sha) = linked_head(&linked);
    // A registration whose session record is gone.
    let mut missing = h.registration(&linked, &linked_key).await.unwrap();
    missing.storage_key = MISSING.into();
    registrations
        .put(repo_id, head_sha, &missing)
        .await
        .unwrap();
    // A session deleted and created again under the same storage key after it linked.
    h.recreate_session(&recreated_key).await;
    // A row whose cluster has no valid notify subject: the append works, the wake-up fails.
    let mut unwakeable = h.registration(&linked, &unwakeable_key).await.unwrap();
    unwakeable.cluster = "no such cluster".into();
    unwakeable.route = Route::Cluster;
    registrations
        .put(repo_id, head_sha, &unwakeable)
        .await
        .unwrap();
    h.comment(true).await;
    delivered(&h, &linked_key, 1).await;
    // The prompt stays in the log for the next worker that picks the session up.
    delivered(&h, &unwakeable_key, 1).await;
    for key in [&stale_key, &unlinked_key, &recreated_key] {
        assert!(
            prompts(&h, key).await.is_empty(),
            "session {key} must not be prompted"
        );
    }
    let metadata = SessionMetadataStore::ensure(&h.js, 1).await.unwrap();
    assert!(
        metadata.get(MISSING).await.unwrap().is_none(),
        "delivery must not create a session that is already gone"
    );
}
