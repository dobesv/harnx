// SPDX-License-Identifier: MIT OR Apache-2.0

//! `Service::pin_from_github`, the API-only pin behind `reviews_link`.

use crate::fixtures::{git, request, Fixture};
use harnx_review::model::{CompareRequest, ReviewTarget};
use std::sync::atomic::Ordering;

#[tokio::test]
async fn pins_without_touching_git_while_the_fetch_is_held() {
    let fixture = Fixture::new().await;
    let main = git(&fixture.remote, &["rev-parse", "refs/heads/main"]).await;
    let service = fixture.service("link-held").await;
    fixture.state.hold_git.store(true, Ordering::SeqCst);

    let linked = service.pin_from_github(request(&fixture)).await.unwrap();

    assert_eq!(fixture.state.git_calls.load(Ordering::SeqCst), 0);
    let snapshot = &linked.snapshot;
    assert_eq!(snapshot.base_sha, main);
    assert_eq!(snapshot.head_sha, fixture.feature);
    assert_eq!(snapshot.merge_base_sha, fixture.base);
    assert_eq!(
        linked.target,
        ReviewTarget::Commit {
            repo_id: 42,
            head_sha: fixture.feature.clone()
        }
    );
    assert!(
        linked.url.ends_with(&format!(
            "/owner/repo/compare/{}...{}?repo_id=42&merge_base_sha={}&base_label=main&head_label=feature%2Fname",
            main, fixture.feature, fixture.base
        )),
        "{}",
        linked.url
    );
    let compare = fixture
        .state
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|(url, _)| url.contains("/compare/"))
        .count();
    assert_eq!(compare, 1);
    fixture.state.hold_git.store(false, Ordering::SeqCst);

    // The page's own comparison yields the same URL once the clone is available.
    let comparison = service.compare(request(&fixture), 42).await.unwrap();
    assert_eq!(comparison.url, linked.url);
}

#[tokio::test]
async fn commit_ids_resolve_and_omit_branch_labels() {
    let fixture = Fixture::new().await;
    let service = fixture.service("link-oids").await;
    let linked = service
        .pin_from_github(CompareRequest {
            base: Some(fixture.base.clone()),
            head: fixture.feature.clone(),
            ..request(&fixture)
        })
        .await
        .unwrap();
    assert_eq!(linked.snapshot.head_sha, fixture.feature);
    assert!(!linked.url.contains("_label="), "{}", linked.url);
}

#[tokio::test]
async fn names_resolve_as_branches_only() {
    let fixture = Fixture::new().await;
    git(&fixture.remote, &["tag", "only-a-tag", &fixture.feature]).await;
    let service = fixture.service("link-tag").await;
    for head in ["missing-branch", "only-a-tag"] {
        let error = service
            .pin_from_github(CompareRequest {
                head: head.into(),
                ..request(&fixture)
            })
            .await
            .unwrap_err();
        assert_eq!(error.code, "ref_unavailable", "{head}");
    }
    let error = service
        .pin_from_github(CompareRequest {
            base: Some("only-a-tag".into()),
            ..request(&fixture)
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, "ref_unavailable");
}

#[tokio::test]
async fn invalid_requests_are_rejected_before_github() {
    let fixture = Fixture::new().await;
    let service = fixture.service("link-invalid").await;
    let before = fixture.state.requests.lock().unwrap().len();
    for request in [
        CompareRequest {
            base: Some("WORKTREE".into()),
            ..request(&fixture)
        },
        CompareRequest {
            head: "WORKTREE".into(),
            ..request(&fixture)
        },
        CompareRequest {
            head: "bad..ref".into(),
            ..request(&fixture)
        },
    ] {
        let error = service.pin_from_github(request).await.unwrap_err();
        assert_eq!(error.code, "invalid_request");
    }
    assert_eq!(fixture.state.requests.lock().unwrap().len(), before);
}

#[tokio::test]
async fn unrelated_histories_fail_like_the_local_comparison() {
    let fixture = Fixture::new().await;
    let tree = git(
        &fixture.checkout,
        &["rev-parse", &format!("{}^{{tree}}", fixture.base)],
    )
    .await;
    let orphan = git(&fixture.checkout, &["commit-tree", &tree, "-m", "orphan"]).await;
    git(
        &fixture.checkout,
        &[
            "push",
            fixture.remote.to_str().unwrap(),
            &format!("{orphan}:refs/heads/unrelated"),
        ],
    )
    .await;
    let unrelated = || CompareRequest {
        head: "unrelated".into(),
        ..request(&fixture)
    };
    let service = fixture.service("link-unrelated").await;
    let api = service.pin_from_github(unrelated()).await.unwrap_err();
    let local = service.compare(unrelated(), 42).await.unwrap_err();
    assert_eq!(
        (api.status, api.code, api.message),
        (local.status, local.code, local.message)
    );
    assert_eq!(api.message, "commits have no merge base");
}

#[tokio::test]
async fn criss_cross_pins_githubs_pick_and_the_page_accepts_it() {
    let fixture = Fixture::new().await;
    let (left, right, expected) = fixture.push_criss_cross().await;
    let expected = expected.as_str();

    let service = fixture.service("link-criss").await;
    let linked = service.pin_from_github(request(&fixture)).await.unwrap();
    assert_eq!(linked.snapshot.merge_base_sha, expected);
    assert!(
        linked.url.contains(&format!("merge_base_sha={expected}")),
        "{}",
        linked.url
    );

    // What the page sends back: the pinned commits plus the merge-base pin.
    let pinned = |merge_base: &str| CompareRequest {
        base: Some(left.clone()),
        head: right.clone(),
        merge_base_sha: Some(merge_base.into()),
        base_label: Some("main".into()),
        head_label: Some("feature/name".into()),
        ..request(&fixture)
    };
    let comparison = service.compare(pinned(expected), 42).await.unwrap();
    assert_eq!(comparison.snapshot.merge_base_sha, expected);
    assert_eq!(comparison.url, linked.url);

    // An ancestor that isn't one of the best merge bases is still refused.
    let error = service
        .compare(pinned(&fixture.base), 42)
        .await
        .unwrap_err();
    assert_eq!(error.message, "merge-base pin does not match comparison");
}
