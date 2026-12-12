// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::fixtures::{file, git, request, Fixture};
use axum::http::StatusCode;
use harnx_review::{model::Source, Service};
use std::sync::atomic::Ordering;

#[tokio::test]
async fn parsed_local_mapping_accepts_confined_checkout_and_supported_github_origins() {
    let f = Fixture::new().await;
    let index = tokio::fs::read(f.checkout.join(".git/index"))
        .await
        .unwrap();
    for (i, origin) in [
        "https://github.com/owner/repo.git",
        "https://github.com/owner/repo",
        "git@github.com:owner/repo.git",
        "ssh://git@github.com/owner/repo.git",
        "ssh://github.com/owner/repo",
    ]
    .iter()
    .enumerate()
    {
        git(&f.checkout, &["remote", "set-url", "origin", origin]).await;
        let mut config = f.local_config(&format!("local-valid-{i}"));
        config.local_root = Some(f.root.path().to_owned());
        config.local_repos = vec!["owner/repo@42=checkout".parse().unwrap()];
        let service = Service::new(config, f.github()).await.unwrap();
        let mut req = request(&f);
        req.source = Source::Local;
        let comparison = service.compare(req, 42).await.unwrap();
        assert_eq!(comparison.snapshot.source, Source::Local);
        assert_eq!(
            serde_json::to_value(comparison.snapshot.review_target()).unwrap()["kind"],
            "local_commit"
        );
        assert_eq!(comparison.snapshot.head_sha, f.feature);
        assert_eq!(
            service
                .file(file(&comparison, "edit.txt"), 42)
                .await
                .unwrap()
                .new_content
                .as_deref(),
            Some("one\nchanged\nthree\n")
        );
        assert_eq!(
            service.git.metrics.fetches.load(Ordering::SeqCst),
            0,
            "local validation must not fetch"
        );
    }
    assert_eq!(
        tokio::fs::read(f.checkout.join(".git/index"))
            .await
            .unwrap(),
        index
    );
}

#[tokio::test]
async fn local_mapping_rejects_missing_root_escape_subdirectory_and_unmapped_repository() {
    let f = Fixture::new().await;
    let confined = f.root.path().join("confined");
    let subdir = f.checkout.join("subdir");
    tokio::fs::create_dir(&confined).await.unwrap();
    tokio::fs::create_dir(&subdir).await.unwrap();
    let mut relative = f.local_config("local-relative");
    relative.local_repos[0].path = "checkout".into();
    let mut escape = f.local_config("local-escape");
    escape.local_root = Some(confined.clone());
    escape.local_repos[0].path = "../checkout".into();
    let mut absolute_escape = f.local_config("local-absolute-escape");
    absolute_escape.local_root = Some(confined);
    let mut subdirectory = f.local_config("local-subdirectory");
    subdirectory.local_repos[0].path = subdir;
    let mut unmapped = f.local_config("local-unmapped");
    unmapped.local_repos.clear();
    for (config, status, message) in [
        (
            relative,
            StatusCode::BAD_REQUEST,
            "relative local mapping requires local-root",
        ),
        (
            escape,
            StatusCode::FORBIDDEN,
            "repository Contents read access required",
        ),
        (
            absolute_escape,
            StatusCode::FORBIDDEN,
            "repository Contents read access required",
        ),
        (
            subdirectory,
            StatusCode::BAD_REQUEST,
            "local mapping must be checkout root",
        ),
        (
            unmapped,
            StatusCode::BAD_REQUEST,
            "repository has no configured local mapping",
        ),
    ] {
        let service = Service::new(config, f.github()).await.unwrap();
        let mut req = request(&f);
        req.source = Source::Local;
        let error = service.compare(req, 42).await.unwrap_err();
        assert_eq!(error.status, status);
        assert_eq!(error.message, message);
        assert_eq!(service.git.metrics.fetches.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn local_mapping_rejects_untrusted_origin_hosts_schemes_ports_and_credentials() {
    let f = Fixture::new().await;
    for (i, origin) in [
        "https://github.com.attacker.example/owner/repo.git",
        "https://gitlab.com/owner/repo.git",
        "http://github.com/owner/repo.git",
        "file:///owner/repo.git",
        "https://github.com:444/owner/repo.git",
        "ssh://git@github.com:2222/owner/repo.git",
        "https://token@github.com/owner/repo.git",
        "https://user:password@github.com/owner/repo.git",
        "ssh://other@github.com/owner/repo.git",
        "ssh://git:password@github.com/owner/repo.git",
        "https://github.com/owner/repo.git?ref=main",
        "https://github.com/owner/repo.git#main",
        "git@github.com:owner/repo/extra.git",
    ]
    .iter()
    .enumerate()
    {
        git(&f.checkout, &["remote", "set-url", "origin", origin]).await;
        let service = Service::new(f.local_config(&format!("local-origin-{i}")), f.github())
            .await
            .unwrap();
        let mut req = request(&f);
        req.source = Source::Local;
        let error = service.compare(req, 42).await.unwrap_err();
        assert_eq!(error.status, StatusCode::FORBIDDEN, "accepted {origin}");
        assert_eq!(error.code, "repository_access_denied");
        assert!(
            !error.message.contains(origin),
            "origin credentials must not leak"
        );
        assert_eq!(service.git.metrics.fetches.load(Ordering::SeqCst), 0);
    }
}
