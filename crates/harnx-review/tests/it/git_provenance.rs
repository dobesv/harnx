// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::fixtures::{git, request, Fixture};
use harnx_review::{
    github::{Backend, Endpoints, Github},
    Service,
};
use std::{path::Path, sync::atomic::Ordering::SeqCst, time::Duration};

async fn new_object(repo: &Path, parent: &str, message: &str) -> String {
    git(
        repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit-tree",
            &format!("{parent}^{{tree}}"),
            "-p",
            parent,
            "-m",
            message,
        ],
    )
    .await
}

#[tokio::test]
async fn branch_publication_uses_the_id_bound_inventory_not_git_transport_names() {
    let f = Fixture::new().await;
    let transport = Fixture::new().await;
    // Same certified history available at both endpoints. Only Git transport changes its
    // branch advertisement; the ID-checked API continues to describe the original repo.
    git(
        &f.remote,
        &[
            "push",
            "--force",
            transport.remote.to_str().unwrap(),
            "refs/heads/*:refs/heads/*",
        ],
    )
    .await;
    git(
        &transport.remote,
        &["update-ref", "refs/heads/shared-history", &f.feature],
    )
    .await;
    let github = Github::with_endpoints(
        Backend::PatFile(f.root.path().join("token")),
        Endpoints::loopback_fixture(f.url.clone(), transport.url.clone()).unwrap(),
    )
    .unwrap();
    let service = Service::new(f.config("verified"), github).await.unwrap();
    transport.state.hold_git.store(true, SeqCst);
    let task = {
        let service = service.clone();
        let comparison = request(&f);
        tokio::spawn(async move { service.compare(comparison, 42).await })
    };
    tokio::time::timeout(
        Duration::from_secs(10),
        transport.state.entered_git.notified(),
    )
    .await
    .expect("Git acquisition started after the API inventory");
    let other = new_object(&transport.remote, &f.feature, "different repository").await;
    git(
        &transport.remote,
        &["update-ref", "refs/heads/feature/name", &other],
    )
    .await;
    git(
        &transport.remote,
        &["update-ref", "refs/heads/transport-only", &other],
    )
    .await;
    transport.state.hold_git.store(false, SeqCst);
    transport.state.release_git.notify_one();
    let comparison = task.await.unwrap().unwrap();
    assert_eq!(comparison.snapshot.head_sha, f.feature);
    let cache = f.root.path().join("verified/42");
    assert_eq!(
        git(&cache, &["rev-parse", "refs/remotes/origin/feature/name"]).await,
        f.feature
    );
    let refs = git(
        &cache,
        &["for-each-ref", "--format=%(refname) %(objectname)"],
    )
    .await;
    assert!(
        !refs.contains("transport-only")
            && !refs.contains("shared-history")
            && !refs.contains(&other)
    );
    let mut pinned = request(&f);
    pinned.head = other;
    assert_eq!(
        service.compare(pinned, 42).await.unwrap_err().code,
        "snapshot_unavailable"
    );
}

#[tokio::test]
async fn loose_unpublished_objects_and_old_cache_bindings_are_not_proofs() {
    let f = Fixture::new().await;
    let (service, comparison) = f.comparison("verified").await;
    let cache = f.root.path().join("verified/42");
    // Model an extra object delivered in a pack or left by an interrupted fetch.
    let other = new_object(&cache, &f.feature, "unreferenced").await;
    let mut pinned = request(&f);
    pinned.head = other.clone();
    assert_eq!(git(&cache, &["cat-file", "-t", &other]).await, "commit");
    assert_eq!(
        service.compare(pinned, 42).await.unwrap_err().code,
        "snapshot_unavailable"
    );
    let mut snapshot = comparison.snapshot;
    snapshot.head_sha = other;
    assert_eq!(
        service
            .verified_snapshot(&snapshot, 42)
            .await
            .err()
            .unwrap()
            .code,
        "snapshot_unavailable"
    );
    drop(service);
    let sidecar = cache.join("harnx-review-binding.json");
    let legacy = br#"{"repo_id":42,"last_used":0,"last_fetch":0}"#;
    tokio::fs::write(&sidecar, legacy).await.unwrap();
    let restarted = f.service("verified").await;
    assert_eq!(
        restarted.compare(request(&f), 42).await.unwrap_err().code,
        "repository_access_denied"
    );
    assert_eq!(tokio::fs::read(&sidecar).await.unwrap(), legacy);
    assert_eq!(restarted.git.metrics.fetches.load(SeqCst), 0);
}

#[tokio::test]
async fn fetched_pack_objects_never_published_are_not_served() {
    let f = Fixture::new().await;
    let (service, comparison) = f.comparison("fetched").await;
    let cache = f.root.path().join("fetched/42");
    // A writer killed between installing a pack and publishing leaves objects that no
    // published root reaches. Install one through a real fetch, without any ref.
    let other = new_object(&f.checkout, &f.feature, "fetched, never published").await;
    git(
        &cache,
        &[
            "-c",
            "fetch.unpackLimit=1",
            "fetch",
            "--no-write-fetch-head",
            "--upload-pack=git -c uploadpack.allowAnySHA1InWant=true upload-pack",
            f.checkout.to_str().unwrap(),
            &other,
        ],
    )
    .await;
    assert_eq!(git(&cache, &["cat-file", "-t", &other]).await, "commit");
    let mut pinned = request(&f);
    pinned.head = other.clone();
    assert_eq!(
        service.compare(pinned, 42).await.unwrap_err().code,
        "snapshot_unavailable"
    );
    let mut snapshot = comparison.snapshot;
    snapshot.head_sha = other;
    assert_eq!(
        service
            .verified_snapshot(&snapshot, 42)
            .await
            .err()
            .unwrap()
            .code,
        "snapshot_unavailable"
    );
}

#[tokio::test]
async fn every_heads_page_must_match_the_full_repository_id_before_any_git_fetch() {
    let f = Fixture::new().await;
    // More than one GraphQL page, and an id not exactly representable as an f64.
    let id = (1u64 << 54) + 1;
    f.state.id.store(id, SeqCst);
    for i in 0..100 {
        git(
            &f.remote,
            &["update-ref", &format!("refs/heads/page-{i:03}"), &f.feature],
        )
        .await;
    }
    f.state.changed_page_id.store(id + 1, SeqCst);
    let service = f.service("pages").await;
    assert_eq!(
        service.compare(request(&f), id).await.unwrap_err().code,
        "repository_access_denied"
    );
    assert_eq!(f.state.git_calls.load(SeqCst), 0);
    assert!(!f.root.path().join("pages").join(id.to_string()).exists());
    f.state.changed_page_id.store(0, SeqCst);
    let mut comparison = request(&f);
    comparison.head = "page-099".into();
    let valid = service.compare(comparison, id).await.unwrap();
    assert_eq!(valid.snapshot.repo.id, id);
    assert_eq!(valid.snapshot.head_sha, f.feature);
}

#[tokio::test]
async fn missing_mismatched_or_partial_commit_node_never_falls_back_to_other_proof() {
    use serde_json::json;
    let f = Fixture::new().await;
    let service = f.service("rejected").await;
    let matching = json!({"oid": f.feature,"repository":{"fullDatabaseId":"42"}});
    for (reply, code) in [
        (json!({"data":{"node":null}}), "repository_access_denied"),
        (
            json!({"data":{"node":{"oid":f.base,"repository":{"fullDatabaseId":42}}}}),
            "repository_access_denied",
        ),
        (
            json!({"data":{"node":matching},"errors":[{"type":"FORBIDDEN"}]}),
            "github_unavailable",
        ),
        (
            json!({"data":{"node":{"oid":f.feature,"repository":{"fullDatabaseId":null}}}}),
            "github_unavailable",
        ),
    ] {
        *f.state.next_graphql_reply.lock().unwrap() = Some(reply);
        assert_eq!(
            service.compare(request(&f), 42).await.unwrap_err().code,
            code
        );
    }
    assert_eq!(f.state.git_calls.load(SeqCst), 0);
    assert!(!f
        .state
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|(path, _)| path.ends_with("/commits/main")));
}

#[tokio::test]
async fn certified_refresh_prunes_old_branch_before_installing_its_slash_replacement() {
    let f = Fixture::new().await;
    git(&f.remote, &["update-ref", "refs/heads/topic", &f.base]).await;
    // No throttle window, so the unknown branch name refetches the inventory.
    let mut config = f.config("verified");
    config.limits.fetch_interval = Duration::ZERO;
    let service = Service::new(config, f.github()).await.unwrap();
    service.compare(request(&f), 42).await.unwrap();
    git(&f.remote, &["update-ref", "-d", "refs/heads/topic"]).await;
    git(
        &f.remote,
        &["update-ref", "refs/heads/topic/new", &f.feature],
    )
    .await;
    let mut compare = request(&f);
    compare.head = "topic/new".into();
    assert_eq!(
        service
            .compare(compare, 42)
            .await
            .unwrap()
            .snapshot
            .head_sha,
        f.feature
    );
    let refs = git(
        &f.root.path().join("verified/42"),
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/remotes/origin/topic",
        ],
    )
    .await;
    assert_eq!(refs, "refs/remotes/origin/topic/new");
}

#[tokio::test]
async fn pat_rotation_restarts_the_entire_contents_proof_but_never_retries_a_user_as_backend() {
    use crate::fixtures::{ROTATED_PAT, TOKEN};
    use harnx_review::github::Secret;
    let f = Fixture::new().await;
    let github = f.github();
    f.state.rotate_after_commit.store(true, SeqCst);
    let repo = f.repo();
    let verified = github.authorize(&repo, Some("main")).await.unwrap();
    assert_eq!(verified.id, 42);
    let requests = std::mem::take(&mut *f.state.requests.lock().unwrap());
    let recorded = |path: &str, token: &str| (path.to_owned(), token.to_owned());
    let metadata = "/repos/owner/repo";
    let proof = "/repos/owner/repo/commits/main";
    assert_eq!(
        requests,
        [
            recorded(metadata, TOKEN),
            recorded(proof, TOKEN),
            recorded("/graphql", TOKEN),
            recorded(proof, ROTATED_PAT),
            recorded("/graphql", ROTATED_PAT)
        ]
    );

    let user = Secret::new("user-token".into()).unwrap();
    assert_eq!(
        github
            .authorize_with_token(&repo, Some("main"), Some(&user))
            .await
            .unwrap_err()
            .status,
        axum::http::StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        *f.state.requests.lock().unwrap(),
        [
            recorded(metadata, user.expose()),
            recorded(proof, user.expose()),
            recorded("/graphql", user.expose())
        ]
    );
}
