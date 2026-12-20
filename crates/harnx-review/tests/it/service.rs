// SPDX-License-Identifier: MIT OR Apache-2.0

use std::{
    sync::{atomic::Ordering, Arc},
    time::Duration,
};

use async_trait::async_trait;
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use harnx_review::{
    auth::VerifiedBrowser,
    config::{LocalRepo, SourceMode},
    error::Result,
    github::{Endpoints, RepoContext, Secret},
    http::{self, AccessControl, AppState, BrowserAccess},
    model::*,
    Service,
};
use serde_json::Value;
use tower::ServiceExt;

use super::fixtures::{file, git, request, set_last_used, DenyFixture, Fixture, TOKEN};

#[tokio::test]
async fn diverged_slash_default_sha_and_file_kinds() {
    let fixture = Fixture::new().await;
    let service = fixture.service("cache-a").await;
    let compare = service.compare(request(&fixture), 42).await.unwrap();
    assert_eq!(compare.snapshot.merge_base_sha, fixture.base);
    assert_eq!(compare.snapshot.head_sha, fixture.feature);
    assert_ne!(compare.snapshot.base_sha, fixture.base);
    assert_eq!(compare.files.len(), 6);
    assert!(!compare.files.iter().any(|f| f.path() == "base-only.txt"));
    let rename = compare
        .files
        .iter()
        .find(|f| f.path() == "renamed.txt")
        .unwrap();
    assert_eq!(rename.status, "R100");
    assert_eq!(rename.old_path.as_deref(), Some("rename.txt"));
    assert!(
        compare
            .files
            .iter()
            .find(|f| f.path() == "binary.bin")
            .unwrap()
            .binary
    );
    assert!(
        compare
            .files
            .iter()
            .find(|f| f.path() == "large.txt")
            .unwrap()
            .large
    );
    assert!(compare
        .files
        .iter()
        .any(|f| f.status == "D" && f.old_path.as_deref() == Some("delete.txt")));
    let contents = service.file(file(&compare, "edit.txt"), 42).await.unwrap();
    assert_eq!(contents.old_content.as_deref(), Some("one\ntwo\nthree\n"));
    assert_eq!(
        contents.new_content.as_deref(),
        Some("one\nchanged\nthree\n")
    );
    assert!(contents.patch.unwrap().contains("-two\n+changed"));
    let quote = service
        .quote(file(&compare, "edit.txt"), 42, Side::New, 2, 2)
        .await
        .unwrap();
    assert_eq!(quote.text, "changed\n");
    assert!(service
        .quote(file(&compare, "edit.txt"), 42, Side::Old, 0, 2)
        .await
        .is_err());
    assert_eq!(
        service
            .file(file(&compare, "binary.bin"), 42)
            .await
            .unwrap()
            .placeholder
            .as_deref(),
        Some("binary")
    );
    assert_eq!(
        service
            .file(file(&compare, "large.txt"), 42)
            .await
            .unwrap()
            .placeholder
            .as_deref(),
        Some("large")
    );
    assert!(compare
        .url
        .starts_with("http://127.0.0.1:8086/review/owner/repo/compare/"));
    assert!(compare.url.contains("head_label=feature%2Fname"));
    assert_eq!(compare.branches.head.as_deref(), Some("feature/name"));
    assert!(compare
        .pr
        .open_url
        .as_ref()
        .unwrap()
        .contains("main...feature%2Fname"));
    let fetches = service.git.metrics.fetches.load(Ordering::SeqCst);
    service.compare(request(&fixture), 42).await.unwrap();
    assert_eq!(
        service.git.metrics.fetches.load(Ordering::SeqCst),
        fetches,
        "fetch throttle"
    );
    let mut default = request(&fixture);
    default.base = None;
    let default = service.compare(default, 42).await.unwrap();
    assert_eq!(
        default.snapshot, compare.snapshot,
        "GitHub default branch determines omitted base"
    );
    let mut sha = request(&fixture);
    sha.head = fixture.feature.clone();
    sha.base = Some(fixture.base.clone());
    let sha = service.compare(sha, 42).await.unwrap();
    assert_eq!(sha.snapshot.head_sha, fixture.feature);
    assert!(sha.pr.open_url.is_none());
    fixture.state.pr.store(true, Ordering::SeqCst);
    let pr = service.compare(request(&fixture), 42).await.unwrap();
    assert_eq!(
        pr.pr.pull_request.unwrap().url,
        "https://github.com/owner/repo/pull/7"
    );
    assert!(fixture
        .state
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(
            |(path, _)| path.contains("head=owner%3Afeature%2Fname") && path.contains("base=main")
        ));
}

#[tokio::test]
async fn pinned_objects_cold_replica_force_push_delete_and_eviction() {
    let fixture = Fixture::new().await;
    let (a, old) = fixture.comparison("cache-a").await;
    // B was cold when A made locator. Git must acquire the exact commits before reading it.
    let b = fixture.service("cache-b").await;
    let content = b.file(file(&old, "edit.txt"), 42).await.unwrap();
    assert_eq!(
        b.quote(file(&old, "edit.txt"), 42, Side::New, 2, 2)
            .await
            .unwrap()
            .text,
        "changed\n"
    );
    assert_eq!(
        content.new_content.as_deref(),
        Some("one\nchanged\nthree\n")
    );
    git(&fixture.checkout, &["reset", "--hard", &fixture.base]).await;
    tokio::fs::write(fixture.checkout.join("edit.txt"), "new forced bytes\n")
        .await
        .unwrap();
    git(&fixture.checkout, &["add", "."]).await;
    git(&fixture.checkout, &["commit", "-m", "replacement"]).await;
    fixture.push().await;
    assert_eq!(
        a.file(file(&old, "edit.txt"), 42)
            .await
            .unwrap()
            .new_content,
        content.new_content
    );
    let mut config = fixture.config("cache-current");
    config.limits.fetch_interval = Duration::ZERO;
    let current = Service::new(config, fixture.github()).await.unwrap();
    let moved = current.compare(request(&fixture), 42).await.unwrap();
    assert_ne!(moved.snapshot.head_sha, old.snapshot.head_sha);
    git(
        &fixture.remote,
        &["update-ref", "-d", "refs/heads/feature/name"],
    )
    .await;
    assert_eq!(
        current
            .compare(request(&fixture), 42)
            .await
            .unwrap_err()
            .code,
        "ref_unavailable"
    );
    // Remove caches and remote unreachable objects. No endpoint may substitute current/default bytes.
    drop(a);
    drop(b);
    tokio::fs::remove_dir_all(fixture.root.path().join("cache-a"))
        .await
        .unwrap();
    tokio::fs::remove_dir_all(fixture.root.path().join("cache-b"))
        .await
        .unwrap();
    git(
        &fixture.remote,
        &["reflog", "expire", "--expire=now", "--all"],
    )
    .await;
    git(&fixture.remote, &["gc", "--prune=now"]).await;
    let cold = fixture.service("cache-b").await;
    assert_eq!(
        cold.file(file(&old, "edit.txt"), 42)
            .await
            .unwrap_err()
            .code,
        "snapshot_unavailable"
    );
    assert_eq!(
        cold.quote(file(&old, "edit.txt"), 42, Side::New, 1, 1)
            .await
            .unwrap_err()
            .status,
        StatusCode::GONE
    );
    let mut permalink = request(&fixture);
    permalink.base = Some(old.snapshot.base_sha.clone());
    permalink.head = old.snapshot.head_sha.clone();
    permalink.merge_base_sha = Some(old.snapshot.merge_base_sha.clone());
    permalink.repo_id = Some(42);
    assert_eq!(
        cold.compare(permalink, 42).await.unwrap_err().code,
        "snapshot_unavailable"
    );
}

#[tokio::test]
async fn missing_refs_respect_throttle_and_identity_binding() {
    let fixture = Fixture::new().await;
    let (service, old) = fixture.comparison("cache-a").await;
    git(
        &fixture.remote,
        &["update-ref", "refs/heads/new/branch", &fixture.feature],
    )
    .await;
    let fetches = service.git.metrics.fetches.load(Ordering::SeqCst);
    let mut missing = request(&fixture);
    missing.head = "new/branch".into();
    // The inventory fetched moments ago is authoritative: no fetch per unknown branch name.
    assert_eq!(
        service.compare(missing.clone(), 42).await.unwrap_err().code,
        "ref_unavailable"
    );
    assert_eq!(service.git.metrics.fetches.load(Ordering::SeqCst), fetches);
    // Once the inventory is older than the throttle window, a missing branch refetches.
    let binding = fixture
        .root
        .path()
        .join("cache-a/42/harnx-review-binding.json");
    let mut value: serde_json::Value =
        serde_json::from_slice(&tokio::fs::read(&binding).await.unwrap()).unwrap();
    value["last_fetch"] = 0.into();
    tokio::fs::write(&binding, value.to_string()).await.unwrap();
    service.compare(missing, 42).await.unwrap();
    assert_eq!(
        service.git.metrics.fetches.load(Ordering::SeqCst),
        fetches + 1
    );
    fixture.state.id.store(99, Ordering::SeqCst);
    assert_eq!(
        service
            .file(file(&old, "edit.txt"), 42)
            .await
            .unwrap_err()
            .status,
        StatusCode::FORBIDDEN
    );
    let new = service.compare(request(&fixture), 99).await.unwrap();
    assert_eq!(new.snapshot.repo.id, 99);
    assert!(fixture.root.path().join("cache-a/42").exists());
    assert!(fixture.root.path().join("cache-a/99").exists());
    let sidecar = fixture
        .root
        .path()
        .join("cache-a/99/harnx-review-binding.json");
    tokio::fs::write(
        sidecar,
        br#"{"provenance":"verified_github_heads","repo_id":42,"last_used":0,"last_fetch":0}"#,
    )
    .await
    .unwrap();
    assert_eq!(
        service
            .compare(request(&fixture), 99)
            .await
            .unwrap_err()
            .status,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn renamed_repository_uses_canonical_name_and_same_id_cache() {
    let fixture = Fixture::new().await;
    let service = fixture.service("cache-a").await;
    service.compare(request(&fixture), 42).await.unwrap();
    *fixture.state.canonical.lock().unwrap() = "new-owner/new-repo".into();
    let renamed = service.compare(request(&fixture), 42).await.unwrap();
    assert_eq!(renamed.snapshot.repo.name.full_name(), "new-owner/new-repo");
    assert!(renamed.url.contains("/review/new-owner/new-repo/compare/"));
    assert_eq!(service.git.metrics.fetches.load(Ordering::SeqCst), 1);
    assert!(fixture
        .state
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|(path, _)| path.starts_with("/repos/new-owner/new-repo/commits/")));
}

#[tokio::test]
async fn contents_permission_and_backend_failure_do_not_read_cache() {
    let fixture = Fixture::new().await;
    let github = fixture.github();
    let metadata_only = Secret::new("metadata-only".into()).unwrap();
    assert_eq!(
        github
            .authorize_with_token(&fixture.repo(), Some("feature/name"), Some(&metadata_only))
            .await
            .unwrap_err()
            .status,
        StatusCode::FORBIDDEN
    );
    let service = fixture.service("cache-a").await;
    let comparison = service.compare(request(&fixture), 42).await.unwrap();
    fixture.state.contents_denied.store(true, Ordering::SeqCst);
    assert_eq!(
        service
            .file(file(&comparison, "edit.txt"), 42)
            .await
            .unwrap_err()
            .status,
        StatusCode::FORBIDDEN
    );
    fixture.state.contents_denied.store(false, Ordering::SeqCst);
    fixture.state.backend_denied.store(true, Ordering::SeqCst);
    assert_eq!(
        service
            .compare(request(&fixture), 42)
            .await
            .unwrap_err()
            .status,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn local_worktree_preserves_staged_index_and_untracked_and_detects_stale() {
    let fixture = Fixture::new().await;
    let mut config = fixture.config("cache-local");
    config.source_mode = SourceMode::ConfiguredLocal;
    config.local_root = Some(fixture.root.path().to_path_buf());
    config.local_repos.push(LocalRepo {
        repo: fixture.repo(),
        expected_id: 42,
        path: "checkout".into(),
    });
    let service = Service::new(config, fixture.github()).await.unwrap();
    tokio::fs::write(fixture.checkout.join("edit.txt"), "staged version\n")
        .await
        .unwrap();
    tokio::fs::write(fixture.checkout.join("staged-new.txt"), "staged new\n")
        .await
        .unwrap();
    git(&fixture.checkout, &["add", "edit.txt", "staged-new.txt"]).await;
    tokio::fs::write(
        fixture.checkout.join("edit.txt"),
        "actual unstaged version\n",
    )
    .await
    .unwrap();
    tokio::fs::write(
        fixture.checkout.join("untracked.txt"),
        "untracked version\n",
    )
    .await
    .unwrap();
    let index = tokio::fs::read(fixture.checkout.join(".git/index"))
        .await
        .unwrap();
    let before = git(&fixture.checkout, &["status", "--porcelain=v1", "-uall"]).await;
    let mut req = request(&fixture);
    req.source = Source::Local;
    req.head = "WORKTREE".into();
    let comparison = service.compare(req, 42).await.unwrap();
    assert!(comparison.snapshot.worktree.is_some());
    assert!(comparison.pr.open_url.is_none());
    assert!(comparison
        .files
        .iter()
        .any(|f| f.path() == "staged-new.txt"));
    let content = service
        .file(file(&comparison, "edit.txt"), 42)
        .await
        .unwrap();
    assert_eq!(
        content.new_content.as_deref(),
        Some("actual unstaged version\n")
    );
    assert_eq!(
        service
            .file(file(&comparison, "untracked.txt"), 42)
            .await
            .unwrap()
            .new_content
            .as_deref(),
        Some("untracked version\n")
    );
    assert_eq!(
        tokio::fs::read(fixture.checkout.join(".git/index"))
            .await
            .unwrap(),
        index
    );
    assert_eq!(
        git(&fixture.checkout, &["status", "--porcelain=v1", "-uall"]).await,
        before
    );
    tokio::fs::write(fixture.checkout.join("untracked.txt"), "changed\n")
        .await
        .unwrap();
    assert_eq!(
        service
            .file(file(&comparison, "edit.txt"), 42)
            .await
            .unwrap_err()
            .code,
        "stale_snapshot"
    );
    // Local branch precedence never fetches for present committed refs.
    let mut req = request(&fixture);
    req.source = Source::Local;
    service.compare(req, 42).await.unwrap();
    assert_eq!(service.git.metrics.fetches.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn github_only_ignores_stale_local_config_and_local_id_and_origin_are_checked() {
    let fixture = Fixture::new().await;
    let mut config = fixture.config("cache-mode");
    config.local_repos.push(LocalRepo {
        repo: fixture.repo(),
        expected_id: 42,
        path: fixture.checkout.clone(),
    });
    let mut req = request(&fixture);
    req.source = Source::Local;
    req.head = "WORKTREE".into();
    let github_only = Service::new(config.clone(), fixture.github())
        .await
        .unwrap();
    assert!(github_only
        .compare(req.clone(), 42)
        .await
        .unwrap_err()
        .message
        .contains("github-only"));
    drop(github_only);
    config.source_mode = SourceMode::ConfiguredLocal;
    config.local_repos[0].expected_id = 999;
    let wrong_id = Service::new(config.clone(), fixture.github())
        .await
        .unwrap();
    assert_eq!(
        wrong_id.compare(req.clone(), 42).await.unwrap_err().status,
        StatusCode::FORBIDDEN
    );
    drop(wrong_id);
    config.local_repos[0].expected_id = 42;
    git(
        &fixture.checkout,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/attacker/other.git",
        ],
    )
    .await;
    let wrong_origin = Service::new(config, fixture.github()).await.unwrap();
    assert_eq!(
        wrong_origin.compare(req, 42).await.unwrap_err().status,
        StatusCode::FORBIDDEN
    );
}

#[cfg(unix)]
#[tokio::test]
async fn local_symlinks_never_expose_target_bytes() {
    let fixture = Fixture::new().await;
    let mut config = fixture.config("cache-local");
    config.source_mode = SourceMode::ConfiguredLocal;
    config.local_repos.push(LocalRepo {
        repo: fixture.repo(),
        expected_id: 42,
        path: fixture.checkout.clone(),
    });
    tokio::fs::write(fixture.root.path().join("outside"), "outside secret")
        .await
        .unwrap();
    std::os::unix::fs::symlink(
        fixture.root.path().join("outside"),
        fixture.checkout.join("link.txt"),
    )
    .unwrap();
    let service = Service::new(config, fixture.github()).await.unwrap();
    let mut req = request(&fixture);
    req.source = Source::Local;
    req.head = "WORKTREE".into();
    let comparison = service.compare(req, 42).await.unwrap();
    let content = service
        .file(file(&comparison, "link.txt"), 42)
        .await
        .unwrap();
    assert_eq!(content.placeholder.as_deref(), Some("symlink_or_submodule"));
    assert!(content.new_content.is_none());
}

struct AllowFixture;
#[async_trait]
impl AccessControl for AllowFixture {
    async fn browser_access(
        &self,
        _: Option<&VerifiedBrowser>,
        _: &RepoName,
        _: Option<&str>,
    ) -> Result<BrowserAccess> {
        Ok(BrowserAccess::Checked(42))
    }
}

#[tokio::test]
async fn subpath_http_gate_compare_file_and_assets() {
    let fixture = Fixture::new().await;
    let service = fixture.service("cache-a").await;
    let deny = http::router(AppState::new(service.clone(), Arc::new(DenyFixture)));
    assert_eq!(
        deny.clone()
            .oneshot(
                Request::builder()
                    .uri("/review/healthz")
                    .body(Body::empty())
                    .unwrap()
            )
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let path = "/review/api/compare?owner=owner&repo=repo&base=main&head=feature%2Fname";
    assert_eq!(
        deny.oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        fixture.state.git_calls.load(Ordering::SeqCst),
        0,
        "deny before backend network/git"
    );
    let app = http::router(AppState::new(service, Arc::new(AllowFixture)));
    let page = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/review/owner/repo/compare/main...feature/name")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let page = String::from_utf8(to_bytes(page.into_body(), 8192).await.unwrap().to_vec()).unwrap();
    assert!(page.contains("<base href=\"http://127.0.0.1:8086/review/\""));
    let response = app
        .clone()
        .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let comparison: Comparison =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    let locator = serde_json::to_string(&file(&comparison, "edit.txt")).unwrap();
    let mut url = url::Url::parse("http://localhost/review/api/file").unwrap();
    url.query_pairs_mut().append_pair("locator", &locator);
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!("{}?{}", url.path(), url.query().unwrap()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
            .unwrap();
    assert_eq!(body["new_content"], "one\nchanged\nthree\n");
}

#[tokio::test]
async fn actual_git_credentials_never_persist_in_remote_config_or_errors() {
    let fixture = Fixture::new().await;
    let service = fixture.service("cache-a").await;
    let comparison = service.compare(request(&fixture), 42).await.unwrap();
    assert!(
        fixture.state.git_calls.load(Ordering::SeqCst) > 0,
        "authenticated smart HTTP was exercised"
    );
    let config = tokio::fs::read_to_string(fixture.root.path().join("cache-a/42/config"))
        .await
        .unwrap();
    assert!(!config.contains(TOKEN));
    assert!(!config.contains("http"));
    assert!(!serde_json::to_string(&comparison).unwrap().contains(TOKEN));
    assert!(!format!("{:?}", Secret::new(TOKEN.into()).unwrap()).contains(TOKEN));
    tokio::fs::write(fixture.root.path().join("token"), "wrong-token")
        .await
        .unwrap();
    let mut config = fixture.config("bad-credentials");
    config.limits.git_timeout = Duration::from_secs(10);
    let bad = Service::new(config, fixture.github()).await.unwrap();
    let error = bad.compare(request(&fixture), 42).await.unwrap_err();
    assert!(!error.to_string().contains(TOKEN));
    assert!(!error.to_string().contains("wrong-token"));
    assert!(
        !fixture.root.path().join("bad-credentials/42").exists(),
        "failed clone is not published"
    );
}

#[tokio::test]
async fn bounded_files_git_output_shared_cache_root_and_active_eviction() {
    let fixture = Fixture::new().await;
    let mut config = fixture.config("cache-bounds");
    config.limits.max_files = 2;
    let service = Service::new(config, fixture.github()).await.unwrap();
    assert_eq!(
        service
            .compare(request(&fixture), 42)
            .await
            .unwrap_err()
            .status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    // A second service opens the same root; per-repository locks coordinate them.
    Service::new(fixture.config("cache-bounds"), fixture.github())
        .await
        .unwrap();
    let mut config = fixture.config("cache-output");
    config.limits.git_output_bytes = 32;
    let bounded = Service::new(config, fixture.github()).await.unwrap();
    assert_eq!(
        bounded
            .compare(request(&fixture), 42)
            .await
            .unwrap_err()
            .code,
        "resource_limit"
    );
    let mut config = fixture.config("cache-idle");
    config.limits.cache_idle_ttl = Duration::from_secs(1);
    let (idle, active) = fixture.locked_service(config).await;
    let sidecar = fixture
        .root
        .path()
        .join("cache-idle/42/harnx-review-binding.json");
    tokio::fs::write(
        &sidecar,
        br#"{"provenance":"verified_github_heads","repo_id":42,"last_used":0,"last_fetch":0}"#,
    )
    .await
    .unwrap();
    set_last_used(
        &fixture.root.path().join("cache-idle/42"),
        std::time::SystemTime::UNIX_EPOCH,
    );
    idle.cache.sweep().await.unwrap();
    assert!(active.path.exists());
    drop(active);
    idle.cache.sweep().await.unwrap();
    assert!(!sidecar.exists());
}

#[test]
fn input_validation() {
    for value in [
        "../x",
        "--upload-pack=evil",
        "a^{tree}",
        "a:b",
        "a..b",
        "a@{1}",
        "/abs",
        "a\\b",
        "a\nb",
        "a.lock",
    ] {
        assert!(validate_ref(value).is_err(), "{value}");
    }
    for value in [
        "../x",
        "/etc/passwd",
        "a/../../b",
        "a\\b",
        "C:/file",
        "a/.git/config",
        "a//b",
    ] {
        assert!(validate_path(value).is_err(), "{value}");
    }
    assert!(validate_ref("feature/name").is_ok());
    assert!(RepoName::new("owner", "repo").is_ok());
    assert!(Endpoints::loopback_fixture(
        url::Url::parse("http://example.com/").unwrap(),
        url::Url::parse("http://127.0.0.1/").unwrap()
    )
    .is_err());
}

#[tokio::test]
async fn app_token_cache_refresh_failure_and_pat_rotation() {
    let fixture = Fixture::new().await;
    let github = fixture.app_github().await;
    let a = github.credential(RepoContext::ById(42)).await.unwrap();
    assert_eq!(a.expose(), TOKEN);
    github.credential(RepoContext::ById(42)).await.unwrap();
    assert_eq!(
        fixture.state.installation_calls.load(Ordering::SeqCst),
        1,
        "fresh installation token reused"
    );
    fixture
        .state
        .unauthorized_once
        .store(true, Ordering::SeqCst);
    github
        .authorize(&fixture.repo(), Some("feature/name"))
        .await
        .unwrap();
    assert_eq!(
        fixture.state.installation_calls.load(Ordering::SeqCst),
        2,
        "401 invalidates cached installation token and retries once"
    );
    github.invalidate_credential(RepoContext::ById(42)).await;
    fixture.state.short_token.store(true, Ordering::SeqCst);
    assert_eq!(
        github
            .credential(RepoContext::ById(42))
            .await
            .unwrap_err()
            .code,
        "github_unavailable",
        "expired/near-expiry token rejected"
    );
    fixture.state.short_token.store(false, Ordering::SeqCst);
    fixture.state.token_fail.store(true, Ordering::SeqCst);
    let error = github.credential(RepoContext::ById(42)).await.unwrap_err();
    assert_eq!(error.code, "github_unavailable");
    assert!(!error.to_string().contains("sentinel"));
    fixture.state.token_fail.store(false, Ordering::SeqCst);
    let service = Service::new(fixture.config("app-cache"), github)
        .await
        .unwrap();
    service.compare(request(&fixture), 42).await.unwrap();
    let pat = fixture.github();
    assert_eq!(
        pat.credential(RepoContext::ById(42))
            .await
            .unwrap()
            .expose(),
        TOKEN
    );
    tokio::fs::write(fixture.root.path().join("token"), "rotated-token")
        .await
        .unwrap();
    assert_eq!(
        pat.credential(RepoContext::ById(42))
            .await
            .unwrap()
            .expose(),
        "rotated-token",
        "PAT file rotation needs no restart"
    );
}

#[tokio::test]
async fn renamed_metadata_redirect_same_origin_only_and_pinned_url_id_is_checked() {
    let fixture = Fixture::new().await;
    let github = fixture.github();
    *fixture.state.metadata_redirect.lock().unwrap() = Some("/repos/new-owner/new-name".into());
    *fixture.state.canonical.lock().unwrap() = "new-owner/new-name".into();
    let repo = github
        .authorize(&fixture.repo(), Some("feature/name"))
        .await
        .unwrap();
    assert_eq!(repo.name.full_name(), "new-owner/new-name");
    *fixture.state.metadata_redirect.lock().unwrap() =
        Some("http://127.0.0.1:1/steal-credential".into());
    assert_eq!(
        github
            .authorize(&fixture.repo(), None)
            .await
            .unwrap_err()
            .code,
        "github_unavailable"
    );
    let service = fixture.service("cache-a").await;
    let mut req = request(&fixture);
    req.repo_id = Some(999);
    assert_eq!(
        service.compare(req, 42).await.unwrap_err().status,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn cold_replica_acquires_explicit_missing_commit_id() {
    let fixture = Fixture::new().await;
    let (_a, old) = fixture.comparison("cache-a").await;
    git(
        &fixture.remote,
        &["update-ref", "refs/tags/retained", &fixture.feature],
    )
    .await;
    git(
        &fixture.remote,
        &["config", "uploadpack.allowTipSHA1InWant", "true"],
    )
    .await;
    git(
        &fixture.remote,
        &["update-ref", "refs/heads/feature/name", &fixture.base],
    )
    .await;
    let cold = fixture.service("cache-cold").await;
    let content = cold.file(file(&old, "edit.txt"), 42).await.unwrap();
    assert_eq!(
        content.new_content.as_deref(),
        Some("one\nchanged\nthree\n")
    );
    assert_eq!(
        cold.git.metrics.fetches.load(Ordering::SeqCst),
        2,
        "full heads fetch plus explicit exact-SHA acquisition"
    );
}

#[tokio::test]
async fn pinned_labels_drive_pr_actions_without_switching_code() {
    let fixture = Fixture::new().await;
    let service = fixture.service("cache-a").await;
    let original = service.compare(request(&fixture), 42).await.unwrap();
    let mut req = request(&fixture);
    req.base = Some(original.snapshot.base_sha.clone());
    req.head = original.snapshot.head_sha.clone();
    req.base_label = Some("main".into());
    req.head_label = Some("feature/name".into());
    req.repo_id = Some(42);
    let reopened = service.compare(req, 42).await.unwrap();
    assert_eq!(reopened.snapshot, original.snapshot);
    assert!(reopened
        .pr
        .open_url
        .unwrap()
        .contains("main...feature%2Fname"));
    assert!(reopened.url.contains("repo_id=42"));
}

#[tokio::test]
async fn held_git_deadline_releases_permits_and_never_publishes_partial_cache() {
    let fixture = Fixture::new().await;
    let mut config = fixture.config("cache-held");
    // Recovery clone uses this same deadline; leave room for real Git/HTTP work under parallel stress.
    config.limits.git_timeout = Duration::from_secs(5);
    // Fetches have their own, longer deadline; the held one is what must expire here.
    config.limits.fetch_timeout = Duration::from_secs(5);
    config.limits.git_processes = 1;
    let service = Service::new(config, fixture.github()).await.unwrap();
    fixture.state.hold_git.store(true, Ordering::SeqCst);
    let entered = fixture.state.entered_git.notified();
    let running = {
        let service = service.clone();
        let req = request(&fixture);
        tokio::spawn(async move { service.compare(req, 42).await })
    };
    tokio::time::timeout(Duration::from_secs(30), entered)
        .await
        .unwrap();
    let error = tokio::time::timeout(Duration::from_secs(30), running)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(error.code, "git_timeout");
    assert!(!fixture.root.path().join("cache-held/42").exists());
    fixture.state.hold_git.store(false, Ordering::SeqCst);
    fixture.state.release_git.notify_one();
    service.compare(request(&fixture), 42).await.unwrap();
}

#[tokio::test]
async fn cache_capacity_evicts_idle_but_not_active_repository() {
    let fixture = Fixture::new().await;
    let mut config = fixture.config("cache-capacity");
    config.limits.max_repositories = 1;
    config.limits.max_repo_bytes = 1_000_000;
    config.limits.max_cache_bytes = 1_000_000;
    let (service, active) = fixture.locked_service(config).await;
    fixture.state.id.store(99, Ordering::SeqCst);
    let error = service.compare(request(&fixture), 99).await.unwrap_err();
    assert_eq!(error.code, "resource_limit");
    assert!(active.path.exists());
    drop(active);
    service.compare(request(&fixture), 99).await.unwrap();
    assert!(!fixture.root.path().join("cache-capacity/42").exists());
    assert!(fixture.root.path().join("cache-capacity/99").exists());
}

#[tokio::test]
async fn configured_assets_have_runtime_base_at_nested_compare_path() {
    let fixture = Fixture::new().await;
    let assets = fixture.root.path().join("assets");
    tokio::fs::create_dir_all(assets.join("assets"))
        .await
        .unwrap();
    tokio::fs::write(assets.join("index.html"), "<!doctype html><html><head><script type=\"module\" src=\"./assets/app.js\"></script><link rel=\"stylesheet\" href=\"./assets/app.css\"></head></html>").await.unwrap();
    tokio::fs::write(
        assets.join("assets/app.js"),
        "export const worker = new Worker(new URL('./worker.js', import.meta.url));",
    )
    .await
    .unwrap();
    tokio::fs::write(assets.join("assets/app.css"), "body{}")
        .await
        .unwrap();
    tokio::fs::write(
        assets.join("assets/worker.js"),
        "self.onmessage = () => {};",
    )
    .await
    .unwrap();
    let mut config = fixture.config("cache-assets");
    config.web_assets = Some(assets);
    let service = Service::new(config, fixture.github()).await.unwrap();
    let app = http::router(AppState::new(service, Arc::new(DenyFixture)));
    let page = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/review/owner/repo/compare/main...feature/name")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let html = String::from_utf8(to_bytes(page.into_body(), 8192).await.unwrap().to_vec()).unwrap();
    assert!(html.contains("<head><base href=\"http://127.0.0.1:8086/review/\">"));
    for (path, mime) in [
        ("app.js", "text/javascript"),
        ("app.css", "text/css"),
        ("worker.js", "text/javascript"),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/review/assets/{path}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(response.headers()["content-type"], mime);
    }
}
