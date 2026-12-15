// SPDX-License-Identifier: MIT OR Apache-2.0

use std::{
    sync::{atomic::Ordering, Arc},
    time::Duration,
};

use async_trait::async_trait;
use axum::{
    body::{to_bytes, Body},
    http::{HeaderMap, Request, StatusCode},
};
use harnx_review::{
    error::Result,
    github::Github,
    http::{self, AccessControl, AppState},
    model::*,
    Service,
};
use tower::ServiceExt;

use super::fixtures::{file, git, request, Fixture};

#[tokio::test]
async fn git_app_auth_refreshes_for_clone_and_uses_verified_default_without_git_lookup() {
    let fixture = Fixture::new().await;
    let github = fixture.app_github().await;
    fixture
        .state
        .git_reject_until_mint
        .store(2, Ordering::SeqCst);
    let service = Service::new(fixture.config("app-cache"), github)
        .await
        .unwrap();
    service.compare(request(&fixture), 42).await.unwrap();
    assert_eq!(
        fixture.state.installation_calls.load(Ordering::SeqCst),
        2,
        "git rejection triggers one fresh installation credential"
    );
    fixture
        .state
        .git_reject_until_mint
        .store(3, Ordering::SeqCst);
    let before = fixture.state.git_calls.load(Ordering::SeqCst);
    let mut req = request(&fixture);
    req.base = None;
    let comparison = service.compare(req, 42).await.unwrap();
    assert_eq!(
        comparison.snapshot.base_sha,
        git(&fixture.remote, &["rev-parse", "main"]).await
    );
    assert_eq!(
        fixture.state.git_calls.load(Ordering::SeqCst),
        before,
        "default branch comes from ID-checked metadata, not another name-addressed ls-remote"
    );
    assert_eq!(fixture.state.installation_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn per_repository_installation_serves_compare_and_git_fetch_from_cached_bindings() {
    let fixture = Fixture::new().await;
    let github = fixture.app_github_with(None).await;
    fixture
        .state
        .git_reject_until_mint
        .store(2, Ordering::SeqCst);
    let service = Service::new(fixture.config("app-cache"), github)
        .await
        .unwrap();
    service.compare(request(&fixture), 42).await.unwrap();
    assert_eq!(
        fixture.state.installation_lookups.load(Ordering::SeqCst),
        2,
        "name lookup, then a git rejection drops the binding and re-resolves by id"
    );
    assert_eq!(fixture.state.installation_calls.load(Ordering::SeqCst), 2);
    service.compare(request(&fixture), 42).await.unwrap();
    assert_eq!(
        fixture.state.installation_lookups.load(Ordering::SeqCst),
        3,
        "the dropped name binding is looked up once more, then re-bound with the id"
    );
    service.compare(request(&fixture), 42).await.unwrap();
    assert_eq!(
        fixture.state.installation_lookups.load(Ordering::SeqCst),
        3,
        "bindings serve later name-first and id requests"
    );
    assert_eq!(fixture.state.installation_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn empty_repository_and_malformed_backend_secret_are_explicit() {
    let fixture = Fixture::new().await;
    fixture.state.empty.store(true, Ordering::SeqCst);
    let service = fixture.service("cache").await;
    let error = service.compare(request(&fixture), 42).await.unwrap_err();
    assert_eq!(error.code, "empty_repository");
    assert_eq!(error.status, StatusCode::UNPROCESSABLE_ENTITY);
    fixture.state.empty.store(false, Ordering::SeqCst);
    tokio::fs::write(fixture.root.path().join("token"), "malformed\nsecret")
        .await
        .unwrap();
    assert_eq!(
        service
            .compare(request(&fixture), 42)
            .await
            .unwrap_err()
            .code,
        "github_unavailable"
    );
}

#[tokio::test]
async fn branch_encoding_preserves_plus_hash_and_percent() {
    let fixture = Fixture::new().await;
    git(
        &fixture.remote,
        &[
            "update-ref",
            "refs/heads/feature/a+b#c%25",
            &fixture.feature,
        ],
    )
    .await;
    let service = fixture.service("cache").await;
    let mut req = request(&fixture);
    req.head = "feature/a+b#c%25".into();
    let comparison = service.compare(req, 42).await.unwrap();
    assert_eq!(comparison.snapshot.head_sha, fixture.feature);
    assert!(comparison
        .url
        .contains("head_label=feature%2Fa%2Bb%23c%2525"));
    assert!(fixture
        .state
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|(url, _)| url.contains("/commits/feature%2Fa+b%23c%2525")));
}

#[tokio::test]
async fn tampered_snapshot_ids_merge_base_and_file_locators_are_rejected() {
    let fixture = Fixture::new().await;
    let service = fixture.service("cache").await;
    let comparison = service.compare(request(&fixture), 42).await.unwrap();
    let mut forged = file(&comparison, "edit.txt");
    forged.file.new_id = forged.file.old_id.clone();
    assert_eq!(
        service.file(forged, 42).await.unwrap_err().status,
        StatusCode::BAD_REQUEST
    );
    let mut forged = file(&comparison, "edit.txt");
    forged.file.new_path = Some("../../outside".into());
    assert_eq!(
        service.file(forged, 42).await.unwrap_err().status,
        StatusCode::BAD_REQUEST
    );
    let mut forged = file(&comparison, "edit.txt");
    forged.snapshot.merge_base_sha = forged.snapshot.head_sha.clone();
    assert_eq!(
        service.file(forged, 42).await.unwrap_err().status,
        StatusCode::BAD_REQUEST
    );
    let mut forged = file(&comparison, "edit.txt");
    forged.snapshot.base_sha = "main".into();
    assert_eq!(
        service.file(forged, 42).await.unwrap_err().status,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn corrupt_other_repo_directory_is_isolated_and_quota_counted() {
    let fixture = Fixture::new().await;
    let config = fixture.config("cache");
    // Provision the private root before adding an unbound repository fixture.
    drop(
        Service::new(config.clone(), fixture.github())
            .await
            .unwrap(),
    );
    tokio::fs::create_dir_all(config.cache_root.join("999"))
        .await
        .unwrap();
    tokio::fs::write(config.cache_root.join("999/invalid"), "untrusted cache")
        .await
        .unwrap();
    let service = Service::new(config, fixture.github()).await.unwrap();
    service.compare(request(&fixture), 42).await.unwrap();
    service.cache.sweep().await.unwrap();
    assert!(
        fixture.root.path().join("cache/999/invalid").exists(),
        "do not evict unknown/unbound files as trusted cache"
    );
    drop(service);
    let mut config = fixture.config("cache");
    config.limits.max_repositories = 1;
    let service = Service::new(config, fixture.github()).await.unwrap();
    fixture.state.id.store(100, Ordering::SeqCst);
    assert_eq!(
        service
            .compare(request(&fixture), 100)
            .await
            .unwrap_err()
            .code,
        "resource_limit"
    );
}

#[tokio::test]
async fn repo_disk_limit_never_publishes_oversized_clone() {
    let fixture = Fixture::new().await;
    let mut config = fixture.config("tiny-cache");
    config.limits.max_repo_bytes = 100;
    config.limits.max_cache_bytes = 100;
    let service = Service::new(config, fixture.github()).await.unwrap();
    assert_eq!(
        service
            .compare(request(&fixture), 42)
            .await
            .unwrap_err()
            .code,
        "resource_limit"
    );
    assert!(!fixture.root.path().join("tiny-cache/42").exists());
}

#[tokio::test]
async fn local_directory_replacement_submodule_and_utf8_stream_boundaries() {
    let fixture = Fixture::new().await;
    tokio::fs::create_dir_all(fixture.checkout.join("nested"))
        .await
        .unwrap();
    tokio::fs::write(fixture.checkout.join("nested/was-file.txt"), "old\n")
        .await
        .unwrap();
    git(&fixture.checkout, &["add", "."]).await;
    git(
        &fixture.checkout,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{},submodule", fixture.base),
        ],
    )
    .await;
    git(&fixture.checkout, &["commit", "-m", "nested and gitlink"]).await;
    tokio::fs::remove_dir_all(fixture.checkout.join("nested"))
        .await
        .unwrap();
    tokio::fs::write(
        fixture.checkout.join("nested"),
        "directory replaced by file\n",
    )
    .await
    .unwrap();
    let mut utf8 = "a".repeat(8191);
    utf8.push_str("é\n");
    tokio::fs::write(fixture.checkout.join("utf8.txt"), &utf8)
        .await
        .unwrap();
    let mut config = fixture.local_config("local");
    config.limits.max_file_bytes = 16 * 1024;
    let service = Service::new(config, fixture.github()).await.unwrap();
    let mut req = request(&fixture);
    req.source = Source::Local;
    req.head = "WORKTREE".into();
    let comparison = service.compare(req, 42).await.unwrap();
    assert!(comparison
        .files
        .iter()
        .any(|file| file.path() == "nested" && file.status == "A"));
    let text = service
        .file(file(&comparison, "utf8.txt"), 42)
        .await
        .unwrap();
    assert_eq!(text.new_content.as_deref(), Some(utf8.as_str()));
    assert!(text.placeholder.is_none());
    assert!(comparison
        .files
        .iter()
        .any(|file| file.path() == "submodule" && file.new_mode.as_deref() == Some("160000")));
    let submodule = service
        .file(file(&comparison, "submodule"), 42)
        .await
        .unwrap();
    assert!(submodule.new_content.is_none());
    assert!(submodule.placeholder.is_some());
    // A local HEAD change is stale even if the unpublished old object later disappears.
    git(&fixture.checkout, &["reset", "--soft", &fixture.base]).await;
    assert_eq!(
        service
            .file(file(&comparison, "utf8.txt"), 42)
            .await
            .unwrap_err()
            .code,
        "stale_snapshot"
    );
}

struct UserProbe {
    github: Arc<Github>,
}
#[async_trait]
impl AccessControl for UserProbe {
    async fn browser_repository(
        &self,
        _: &HeaderMap,
        repo: &RepoName,
        reference: Option<&str>,
    ) -> Result<u64> {
        Ok(self
            .github
            .authorize_with_token(
                repo,
                reference,
                Some(&harnx_review::github::Secret::new("user-token".into())?),
            )
            .await?
            .id)
    }
}

#[tokio::test]
async fn post_compare_snapshot_and_file_are_gated_under_subpath() {
    let fixture = Fixture::new().await;
    let service = fixture.service("cache").await;
    let app = http::router(AppState::new(
        service,
        Arc::new(UserProbe {
            github: fixture.github(),
        }),
    ));
    async fn post<T: serde::de::DeserializeOwned>(
        app: axum::Router,
        path: &str,
        body: impl serde::Serialize,
    ) -> T {
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(path)
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&body).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap()).unwrap()
    }
    let comparison: Comparison = post(app.clone(), "/review/api/compare", request(&fixture)).await;
    let verified: serde_json::Value =
        post(app.clone(), "/review/api/snapshot", &comparison.snapshot).await;
    assert_eq!(verified["snapshot"]["repo"]["id"], 42);
    let contents: FileContent = post(app, "/review/api/file", file(&comparison, "edit.txt")).await;
    assert_eq!(
        contents.new_content.as_deref(),
        Some("one\nchanged\nthree\n")
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn actual_git_process_arguments_do_not_contain_backend_secret() {
    let fixture = Fixture::new().await;
    let mut config = fixture.config("held");
    config.limits.git_timeout = Duration::from_secs(20);
    let service = Service::new(config, fixture.github()).await.unwrap();
    fixture.state.hold_git.store(true, Ordering::SeqCst);
    let entered = fixture.state.entered_git.notified();
    let req = request(&fixture);
    let running = tokio::spawn(async move { service.compare(req, 42).await });
    tokio::time::timeout(Duration::from_secs(10), entered)
        .await
        .unwrap();
    let mut processes = tokio::fs::read_dir("/proc").await.unwrap();
    let mut git_remote_found = false;
    while let Some(process) = processes.next_entry().await.unwrap() {
        let Ok(bytes) = tokio::fs::read(process.path().join("cmdline")).await else {
            continue;
        };
        let args = String::from_utf8_lossy(&bytes);
        assert!(
            !args.contains(super::fixtures::TOKEN),
            "credential present in process arguments"
        );
        git_remote_found |= args.contains(fixture.url.as_str()) && args.contains("git");
    }
    assert!(git_remote_found, "actual in-flight Git transport inspected");
    fixture.state.hold_git.store(false, Ordering::SeqCst);
    fixture.state.release_git.notify_one();
    running.await.unwrap().unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn local_fetch_disables_hooks_external_diff_and_textconv_without_index_writes() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new().await;
    let marker = fixture.root.path().join("hook-ran");
    let script = format!("#!/bin/sh\nprintf invoked > '{}'\n", marker.display());
    for path in [
        fixture.checkout.join(".git/hooks/reference-transaction"),
        fixture.checkout.join("reference-transaction"),
        fixture.checkout.join(".git/reference-transaction"),
    ] {
        tokio::fs::write(&path, &script).await.unwrap();
        tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .await
            .unwrap();
    }
    let external = fixture.checkout.join("reference-transaction");
    git(
        &fixture.checkout,
        &["config", "diff.external", external.to_str().unwrap()],
    )
    .await;
    git(
        &fixture.checkout,
        &[
            "config",
            "diff.sentinel.textconv",
            external.to_str().unwrap(),
        ],
    )
    .await;
    tokio::fs::write(
        fixture.checkout.join(".gitattributes"),
        "*.txt diff=sentinel\n",
    )
    .await
    .unwrap();
    git(
        &fixture.remote,
        &["update-ref", "refs/heads/remote-only", &fixture.feature],
    )
    .await;
    let index = tokio::fs::read(fixture.checkout.join(".git/index"))
        .await
        .unwrap();
    let config = fixture.local_config("local-hooks");
    let service = Service::new(config, fixture.github()).await.unwrap();
    let mut req = request(&fixture);
    req.source = Source::Local;
    req.head = "remote-only".into();
    let comparison = service.compare(req, 42).await.unwrap();
    service
        .file(file(&comparison, "edit.txt"), 42)
        .await
        .unwrap();
    assert!(
        !marker.exists(),
        "no configured/root hook, external diff or textconv executes"
    );
    assert_eq!(
        tokio::fs::read(fixture.checkout.join(".git/index"))
            .await
            .unwrap(),
        index
    );
}

#[tokio::test]
async fn local_url_rewrite_cannot_send_credentials_to_another_repository() {
    let fixture = Fixture::new().await;
    let receiver = Fixture::new().await;
    // Local origin still declares owner/repo, but a malicious checkout config rewrites Git's actual destination.
    git(
        &fixture.checkout,
        &[
            "config",
            &format!("url.{}stolen/repo.git.insteadOf", receiver.url),
            &format!("{}owner/repo.git", fixture.url),
        ],
    )
    .await;
    // A certified tip already present in the checkout needs no network transfer.
    // Give this fixture a remote-only object so the credential guard is exercised.
    let tip = git(
        &fixture.remote,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit-tree",
            "HEAD^{tree}",
            "-p",
            "HEAD",
            "-m",
            "remote only",
        ],
    )
    .await;
    git(
        &fixture.remote,
        &["update-ref", "refs/heads/remote-only", &tip],
    )
    .await;
    let config = fixture.local_config("local-rewrite");
    let service = Service::new(config, fixture.github()).await.unwrap();
    let mut req = request(&fixture);
    req.source = Source::Local;
    req.head = "remote-only".into();
    assert_eq!(
        service.compare(req, 42).await.unwrap_err().code,
        "git_failed"
    );
    assert!(
        receiver.state.git_calls.load(Ordering::SeqCst) > 0,
        "actual rewritten destination challenged Git"
    );
    assert_eq!(
        receiver.state.git_authenticated.load(Ordering::SeqCst),
        0,
        "askpass refuses a different remote origin/path"
    );
}

#[tokio::test]
async fn cache_sweep_and_open_race_preserves_exact_active_objects() {
    let fixture = Fixture::new().await;
    let mut config = fixture.config("sweep-race");
    config.limits.cache_idle_ttl = Duration::from_nanos(1);
    let service = Service::new(config, fixture.github()).await.unwrap();
    let comparison = service.compare(request(&fixture), 42).await.unwrap();
    let locator = file(&comparison, "edit.txt");
    let start = Arc::new(tokio::sync::Barrier::new(3));
    let reader = {
        let service = service.clone();
        let start = start.clone();
        tokio::spawn(async move {
            start.wait().await;
            for _ in 0..20 {
                let bytes = service.file(locator.clone(), 42).await.unwrap();
                assert_eq!(bytes.new_content.as_deref(), Some("one\nchanged\nthree\n"));
            }
        })
    };
    let sweeper = {
        let service = service.clone();
        let start = start.clone();
        tokio::spawn(async move {
            start.wait().await;
            for _ in 0..100 {
                service.cache.sweep().await.unwrap();
                tokio::task::yield_now().await;
            }
        })
    };
    start.wait().await;
    tokio::time::timeout(Duration::from_secs(60), async {
        reader.await.unwrap();
        sweeper.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn replica_render_limits_and_presentation_flags_cannot_change_pinned_file_identity() {
    let fixture = Fixture::new().await;
    let a = fixture.service("cache-a").await;
    let comparison = a.compare(request(&fixture), 42).await.unwrap();
    assert_eq!(
        comparison.target,
        ReviewTarget::Commit {
            repo_id: 42,
            head_sha: fixture.feature.clone()
        }
    );
    let mut locator = file(&comparison, "edit.txt");
    locator.file.binary = true;
    locator.file.large = true;
    locator.file.additions = Some(999);
    let content = a.file(locator, 42).await.unwrap();
    assert!(content.placeholder.is_none());
    assert_ne!(content.file.additions, Some(999));
    let mut config = fixture.config("cache-b");
    config.limits.max_file_bytes = 4;
    let b = Service::new(config, fixture.github()).await.unwrap();
    let bounded = b.file(file(&comparison, "edit.txt"), 42).await.unwrap();
    assert_eq!(
        bounded.file.new_id,
        file(&comparison, "edit.txt").file.new_id
    );
    assert_eq!(bounded.placeholder.as_deref(), Some("large"));
    let config = fixture.local_config("local-target");
    let local = Service::new(config, fixture.github()).await.unwrap();
    let mut req = request(&fixture);
    req.source = Source::Local;
    req.head = "WORKTREE".into();
    let worktree = local.compare(req, 42).await.unwrap();
    assert!(matches!(
        worktree.target,
        ReviewTarget::Worktree { repo_id: 42, .. }
    ));
    assert_ne!(
        worktree.target, comparison.target,
        "WORKTREE never shares pushed-commit review identity"
    );
}

#[tokio::test]
async fn criss_cross_uses_github_best_ancestor_and_cold_reopen_keeps_it() {
    let fixture = Fixture::new().await;
    let tree = git(
        &fixture.checkout,
        &["rev-parse", &format!("{}^{{tree}}", fixture.base)],
    )
    .await;
    let a = git(
        &fixture.checkout,
        &["commit-tree", &tree, "-p", &fixture.base, "-m", "side a"],
    )
    .await;
    let b = git(
        &fixture.checkout,
        &["commit-tree", &tree, "-p", &fixture.base, "-m", "side b"],
    )
    .await;
    let left = git(
        &fixture.checkout,
        &["commit-tree", &tree, "-p", &a, "-p", &b, "-m", "left merge"],
    )
    .await;
    let right = git(
        &fixture.checkout,
        &[
            "commit-tree",
            &tree,
            "-p",
            &b,
            "-p",
            &a,
            "-m",
            "right merge",
        ],
    )
    .await;
    git(
        &fixture.checkout,
        &[
            "push",
            "--force",
            fixture.remote.to_str().unwrap(),
            &format!("{left}:refs/heads/main"),
            &format!("{right}:refs/heads/feature/name"),
        ],
    )
    .await;
    let candidates = git(&fixture.remote, &["merge-base", "--all", &left, &right]).await;
    assert_eq!(candidates.lines().count(), 2);
    let expected = candidates.lines().last().unwrap();
    let service = fixture.service("criss-a").await;
    let comparison = service.compare(request(&fixture), 42).await.unwrap();
    assert_eq!(comparison.snapshot.merge_base_sha, expected);
    let calls = || {
        fixture
            .state
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(url, _)| url.contains("/compare/"))
            .count()
    };
    assert_eq!(
        calls(),
        1,
        "GitHub selects among multiple best ancestors once"
    );
    let cold = fixture.service("criss-b").await;
    cold.verified_snapshot(&comparison.snapshot, 42)
        .await
        .unwrap();
    let mut pinned = request(&fixture);
    pinned.base = Some(comparison.snapshot.base_sha.clone());
    pinned.head = comparison.snapshot.head_sha.clone();
    pinned.merge_base_sha = Some(comparison.snapshot.merge_base_sha.clone());
    pinned.repo_id = Some(42);
    cold.compare(pinned, 42).await.unwrap();
    assert!(comparison
        .url
        .contains(&format!("merge_base_sha={expected}")));
    assert_eq!(
        calls(),
        1,
        "pinned reopen validates ancestor membership locally instead of selecting again"
    );
}

#[tokio::test]
async fn public_base_root_with_and_without_slash_is_served_by_router_and_binary() {
    use tokio::io::AsyncBufReadExt;
    let fixture = Fixture::new().await;
    let service = fixture.service("root-router").await;
    let app = http::router(AppState::new(service, Arc::new(http::DenyAccess)));
    for path in ["/review", "/review/"] {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert!(
            String::from_utf8(to_bytes(response.into_body(), 8192).await.unwrap().to_vec())
                .unwrap()
                .contains("<base href=")
        );
    }
    let assets = fixture.root.path().join("binary-assets");
    tokio::fs::create_dir_all(&assets).await.unwrap();
    tokio::fs::write(
        assets.join("index.html"),
        "<!doctype html><html><head><title>fixture</title></head><body>assets</body></html>",
    )
    .await
    .unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_harnx-review"))
        .args([
            "--addr",
            "127.0.0.1:0",
            "--public-base",
            "http://127.0.0.1:8086/review/",
            "--cache-root",
        ])
        .arg(fixture.root.path().join("root-binary"))
        .arg("--github-token-file")
        .arg(fixture.root.path().join("token"))
        .arg("--web-assets")
        .arg(&assets)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = tokio::io::BufReader::new(child.stderr.take().unwrap()).lines();
    let line = tokio::time::timeout(Duration::from_secs(30), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let addr = line
        .strip_prefix("harnx-review listening on ")
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    for path in ["/review", "/review/"] {
        let response = client
            .get(format!("http://{addr}{path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "binary {path}");
        assert!(response
            .text()
            .await
            .unwrap()
            .contains("<base href=\"http://127.0.0.1:8086/review/\""));
    }
    child.kill().await.unwrap();
    child.wait().await.unwrap();
}

#[tokio::test]
async fn realistic_missing_sha_422_keeps_warm_objects_and_returns_410_when_cold() {
    let fixture = Fixture::new().await;
    let service = fixture.service("warm-422").await;
    let comparison = service.compare(request(&fixture), 42).await.unwrap();
    git(
        &fixture.remote,
        &["update-ref", "refs/heads/feature/name", &fixture.base],
    )
    .await;
    git(
        &fixture.remote,
        &["reflog", "expire", "--expire=now", "--all"],
    )
    .await;
    git(&fixture.remote, &["gc", "--prune=now"]).await;
    let warm = service
        .file(file(&comparison, "edit.txt"), 42)
        .await
        .unwrap();
    assert_eq!(warm.new_content.as_deref(), Some("one\nchanged\nthree\n"));
    assert!(fixture
        .state
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|(url, _)| url.ends_with("/commits/main")));
    let cold = fixture.service("cold-422").await;
    assert_eq!(
        cold.file(file(&comparison, "edit.txt"), 42)
            .await
            .unwrap_err()
            .code,
        "snapshot_unavailable"
    );
    let default_probes = || {
        fixture
            .state
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(url, _)| url.ends_with("/commits/main"))
            .count()
    };
    let before = default_probes();
    *fixture.state.commit_error.lock().unwrap() = Some("Validation Failed".into());
    assert_eq!(
        service
            .file(file(&comparison, "edit.txt"), 42)
            .await
            .unwrap_err()
            .code,
        "github_unavailable"
    );
    assert_eq!(
        default_probes(),
        before,
        "arbitrary validation failure must not fall back to published Contents proof"
    );
    *fixture.state.commit_error.lock().unwrap() =
        Some("No commit found for SHA: another-sha".into());
    assert_eq!(
        service
            .file(file(&comparison, "edit.txt"), 42)
            .await
            .unwrap_err()
            .code,
        "github_unavailable"
    );
}
