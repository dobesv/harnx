// SPDX-License-Identifier: MIT OR Apache-2.0

//! `reviews_link` answers from the GitHub API alone and bounds the time it spends there.

use super::{
    instances, token_file,
    tools::{message, Harness},
    Local,
};
use crate::{fixtures::git, nats_auth::fixture::AuthFixture};
use axum::http::StatusCode;
use harnx_review::{auth::config::OAuthProvider, cache::RepoState, model::ReviewTarget};
use serde_json::json;
use std::{sync::atomic::Ordering, time::Duration};

#[tokio::test]
async fn link_answers_while_the_clone_fetch_is_held() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let h = Harness::new(&f, None).await;
    h.local.ready().await;
    let key = h.local_session("local-held").await;
    let main = git(&f.git.remote, &["rev-parse", "refs/heads/main"]).await;
    f.git.state.hold_git.store(true, Ordering::SeqCst);
    let before = f.git.state.git_calls.load(Ordering::SeqCst);

    let linked = tokio::time::timeout(Duration::from_secs(30), h.link(&key))
        .await
        .expect("link must not wait for git")
        .unwrap();

    let cache = &h.local.runtime.service.cache;
    // The link started the cold clone and returned while it is held.
    assert_ne!(cache.probe(42).await.unwrap(), RepoState::Ready);
    assert_eq!(linked["head_sha"], f.git.feature.as_str());
    assert_eq!(
        linked["url"],
        format!(
            "{}/owner/repo/compare/{}...{}?repo_id=42&merge_base_sha={}&base_label=main&head_label=feature%2Fname",
            h.local.base().trim_end_matches('/'),
            main,
            f.git.feature,
            f.git.base
        )
    );
    assert!(h.registration(&linked, &key).await.is_some());
    // Registration and submitted feedback are usable before the background clone finishes.
    let feedback = tokio::time::timeout(
        Duration::from_secs(15),
        h.call(
            &key,
            "feedback",
            json!({"repo_id":42,"head_sha":linked["head_sha"],"generation":linked["generation"],"byte_offset":0}),
        ),
    )
    .await
    .expect("feedback must not wait for git")
    .unwrap();
    assert_eq!(feedback["review_exists"], true);
    assert_eq!(feedback["ready"], false);
    assert_eq!(feedback["generation"], linked["generation"]);
    let projection: serde_json::Value =
        serde_json::from_str(feedback["text"].as_str().unwrap()).unwrap();
    assert_eq!(projection["comments"], json!([]));
    assert_eq!(projection["reviewers"], json!([]));
    f.git.state.hold_git.store(false, Ordering::SeqCst);
    f.git.state.release_git.notify_waiters();
    // No code request yet: the clone the link kicked off finishes on its own.
    let start = std::time::Instant::now();
    while cache.probe(42).await.unwrap() != RepoState::Ready
        || cache.try_elect(42).unwrap().is_none()
    {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "the link didn't start a clone"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(f.git.state.git_calls.load(Ordering::SeqCst) > before);
}

#[tokio::test]
async fn link_rejects_missing_branches_tags_and_bad_arguments() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    git(&f.git.remote, &["tag", "only-a-tag", &f.git.feature]).await;
    let h = Harness::new(&f, None).await;
    h.local.ready().await;
    let key = h.local_session("local-refs").await;
    let link = |args| h.call(&key, "link", args);

    for head in ["missing-branch", "only-a-tag"] {
        let error = message(link(json!({"repo": "owner/repo", "head": head})).await);
        assert!(error.starts_with("ref_unavailable:"), "{head}: {error}");
    }
    for args in [
        json!({"repo": "owner/repo", "head": "feature/name", "base": "WORKTREE"}),
        json!({"repo": "owner/repo", "head": "WORKTREE"}),
        json!({"repo": "owner/repo", "head": "bad..ref"}),
    ] {
        let error = message(link(args.clone()).await);
        assert!(error.starts_with("invalid_request:"), "{args}: {error}");
    }
}

#[tokio::test]
async fn link_reports_unrelated_histories_and_denied_access() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let tree = git(
        &f.git.checkout,
        &["rev-parse", &format!("{}^{{tree}}", f.git.base)],
    )
    .await;
    let orphan = git(&f.git.checkout, &["commit-tree", &tree, "-m", "orphan"]).await;
    git(
        &f.git.checkout,
        &[
            "push",
            f.git.remote.to_str().unwrap(),
            &format!("{orphan}:refs/heads/unrelated"),
        ],
    )
    .await;
    let h = Harness::new(&f, None).await;
    h.local.ready().await;
    let key = h.local_session("local-unrelated").await;

    let error = message(
        h.call(
            &key,
            "link",
            json!({"repo": "owner/repo", "head": "unrelated"}),
        )
        .await,
    );
    assert_eq!(error, "invalid_request: commits have no merge base");

    f.state.service_denied.store(true, Ordering::SeqCst);
    let error = message(h.link(&key).await);
    assert!(error.starts_with("repository_access_denied:"), "{error}");
}

#[tokio::test]
async fn a_stalled_github_times_out_before_anything_is_written() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let local = Local::start(&f, instances(&f), token_file(&f)).await;
    let h = Harness::with_link_deadline(&f, local, None, Duration::from_secs(1)).await;
    h.local.ready().await;
    let key = h.local_session("local-stalled").await;
    f.state.hold_compare.store(true, Ordering::SeqCst);

    let error = message(h.link(&key).await);
    assert!(error.starts_with("github_timeout:"), "{error}");

    let target = ReviewTarget::Commit {
        repo_id: 42,
        head_sha: f.git.feature.clone(),
    };
    assert!(h.local.runtime.store.read(&target).await.unwrap().is_none());
    let unlinked = json!({"repo": {"id": 42}, "head_sha": f.git.feature});
    assert!(h.registration(&unlinked, &key).await.is_none());
}

#[tokio::test]
async fn the_page_accepts_githubs_criss_cross_pin_over_http() {
    let f = AuthFixture::new(OAuthProvider::OAuthApp).await;
    let (main, feature, expected) = f.git.push_criss_cross().await;
    let h = Harness::new(&f, None).await;
    h.local.ready().await;
    let key = h.local_session("local-criss").await;

    let linked = h.link(&key).await.unwrap();
    let url = linked["url"].as_str().unwrap();
    assert!(url.contains(&format!("merge_base_sha={expected}")), "{url}");

    // The page's compare request, built from the link's pins.
    let compare = |merge_base: &str| {
        format!(
            "/api/compare?owner=owner&repo=repo&repo_id=42&base={main}&head={feature}\
             &merge_base_sha={merge_base}&base_label=main&head_label=feature%2Fname"
        )
    };
    let (status, comparison) = h.local.get(&compare(&expected)).await;
    assert_eq!(status, StatusCode::OK, "{comparison}");
    assert_eq!(comparison["snapshot"]["merge_base_sha"], expected.as_str());

    // An ancestor outside `merge-base --all` is still refused.
    let (status, error) = h.local.get(&compare(&f.git.base)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(error["message"], "merge-base pin does not match comparison");
}
