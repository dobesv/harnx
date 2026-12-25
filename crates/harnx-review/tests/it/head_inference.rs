// SPDX-License-Identifier: MIT OR Apache-2.0

//! Head branch inference for reviews linked by commit id rather than branch name.

use std::sync::atomic::Ordering;

use harnx_review::{model::*, Service};

use super::fixtures::{git, request, Fixture};

/// The locator `reviews_link` builds for a commit id: both SHAs pinned, `base_label=main` and
/// no head label.
fn commit_locator(fixture: &Fixture, original: &Comparison) -> CompareRequest {
    let mut req = request(fixture);
    req.base = Some(original.snapshot.base_sha.clone());
    req.head = original.snapshot.head_sha.clone();
    req.merge_base_sha = Some(original.snapshot.merge_base_sha.clone());
    req.base_label = Some("main".into());
    req.repo_id = Some(42);
    req
}

/// Runs `git` in the managed clone serving `original`, to set its tracking refs directly.
async fn in_cache(service: &Service, original: &Comparison, args: &[&str]) {
    let (handle, _) = service
        .verified_snapshot(&original.snapshot, 42)
        .await
        .unwrap();
    git(&handle.path, args).await;
}

#[tokio::test]
async fn commit_id_review_infers_its_only_branch() {
    let fixture = Fixture::new().await;
    let service = fixture.service("cache-a").await;
    let original = service.compare(request(&fixture), 42).await.unwrap();
    // A symbolic origin/HEAD on the same commit is an alias, not a second branch.
    in_cache(
        &service,
        &original,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/feature/name",
        ],
    )
    .await;
    let inferred = service
        .compare(commit_locator(&fixture, &original), 42)
        .await
        .unwrap();
    assert_eq!(inferred.snapshot, original.snapshot);
    assert_eq!(inferred.branches.base.as_deref(), Some("main"));
    assert_eq!(inferred.branches.head.as_deref(), Some("feature/name"));
    assert!(inferred.branches.remote_head_matches_pin);
    assert_eq!(
        inferred.pr.open_url.as_deref(),
        Some("https://github.com/owner/repo/compare/main...feature%2Fname?expand=1")
    );
    assert!(inferred.url.contains("head_label=feature%2Fname"));
    // An explicit head label wins over the branch on the pinned commit.
    let mut labeled = commit_locator(&fixture, &original);
    labeled.head_label = Some("other/label".into());
    let labeled = service.compare(labeled, 42).await.unwrap();
    assert_eq!(labeled.branches.head.as_deref(), Some("other/label"));
    assert!(!labeled.branches.remote_head_matches_pin);
    assert!(labeled.url.contains("head_label=other%2Flabel"));
    fixture.state.pr.store(true, Ordering::SeqCst);
    let existing = service
        .compare(commit_locator(&fixture, &original), 42)
        .await
        .unwrap();
    assert_eq!(
        existing.pr.pull_request.unwrap().url,
        "https://github.com/owner/repo/pull/7"
    );
    assert!(existing.pr.open_url.is_none());
}

#[tokio::test]
async fn commit_id_review_infers_nothing_from_shared_default_base_or_moved_tips() {
    let fixture = Fixture::new().await;
    let mut config = fixture.config("cache-a");
    // The default 30s interval could expire mid-test and trigger a refetch.
    config.limits.fetch_interval = std::time::Duration::from_secs(300);
    let service = Service::new(config, fixture.github()).await.unwrap();
    let original = service.compare(request(&fixture), 42).await.unwrap();
    let uninferred = |comparison: Comparison| {
        assert_eq!(comparison.snapshot, original.snapshot);
        assert_eq!(comparison.branches.head, None);
        assert!(!comparison.branches.remote_head_matches_pin);
        assert!(comparison.pr.open_url.is_none());
        assert!(comparison.pr.pull_request.is_none());
        assert!(!comparison.url.contains("head_label="));
    };
    let set = |reference: &'static str, oid: String| {
        let (service, original) = (service.clone(), original.clone());
        async move {
            in_cache(
                &service,
                &original,
                &[
                    "update-ref",
                    &format!("refs/remotes/origin/{reference}"),
                    &oid,
                ],
            )
            .await
        }
    };

    // Two branches on the pinned commit: either could be the review's.
    set("other", fixture.feature.clone()).await;
    uninferred(
        service
            .compare(commit_locator(&fixture, &original), 42)
            .await
            .unwrap(),
    );
    in_cache(
        &service,
        &original,
        &["update-ref", "-d", "refs/remotes/origin/other"],
    )
    .await;

    // The branch moved past the pin, so no tip matches.
    set("feature/name", fixture.base.clone()).await;
    uninferred(
        service
            .compare(commit_locator(&fixture, &original), 42)
            .await
            .unwrap(),
    );

    // The only branch left on the commit has a name the compare API rejects as a label. Putting
    // it in the permalink as `head_label` would make the link fail to reopen.
    for name in ["WORKTREE", &"a".repeat(40)] {
        let reference = format!("refs/remotes/origin/{name}");
        in_cache(
            &service,
            &original,
            &["update-ref", &reference, &fixture.feature],
        )
        .await;
        uninferred(
            service
                .compare(commit_locator(&fixture, &original), 42)
                .await
                .unwrap(),
        );
        in_cache(&service, &original, &["update-ref", "-d", &reference]).await;
    }

    // Only the base branch is on the commit.
    set("release", fixture.feature.clone()).await;
    let mut release = commit_locator(&fixture, &original);
    release.base_label = Some("release".into());
    uninferred(service.compare(release.clone(), 42).await.unwrap());
    in_cache(
        &service,
        &original,
        &["update-ref", "-d", "refs/remotes/origin/release"],
    )
    .await;

    // Only the default branch is on the commit, even when the review's base is another branch.
    set("main", fixture.feature.clone()).await;
    uninferred(service.compare(release, 42).await.unwrap());
    uninferred(
        service
            .compare(commit_locator(&fixture, &original), 42)
            .await
            .unwrap(),
    );
}
