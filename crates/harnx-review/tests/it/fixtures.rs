// SPDX-License-Identifier: MIT OR Apache-2.0

use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use axum::{
    body::{to_bytes, Body},
    extract::{Request, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use base64::Engine;
use harnx_review::{
    config::{Limits, LocalRepo, ServiceConfig, SourceMode},
    github::{Backend, Endpoints, Github},
    model::{CompareRequest, Comparison, FileRequest, RepoName, Source},
    Service,
};
use serde_json::json;
use tokio::{io::AsyncWriteExt, process::Command};
use url::Url;

/// Browser gate that refuses every request, for router tests that need no signed-in user.
pub struct DenyFixture;
#[async_trait::async_trait]
impl harnx_review::http::AccessControl for DenyFixture {
    async fn browser_access(
        &self,
        _: Option<&harnx_review::auth::VerifiedBrowser>,
        _: &RepoName,
        _: Option<&str>,
    ) -> harnx_review::error::Result<harnx_review::http::BrowserAccess> {
        Err(harnx_review::error::Error::new(
            StatusCode::UNAUTHORIZED,
            "authentication_required",
            "GitHub browser authentication required",
        ))
    }
}

pub const TOKEN: &str = "fixture-backend-secret-do-not-log";
pub const ROTATED_PAT: &str = "fixture-rotated-pat";

pub struct Fixture {
    repo_name: RepoName,
    pub root: tempfile::TempDir,
    pub checkout: PathBuf,
    pub remote: PathBuf,
    pub base: String,
    pub feature: String,
    pub url: Url,
    pub state: Arc<FixtureState>,
    server: tokio::task::JoinHandle<()>,
}

pub struct FixtureState {
    pub root: PathBuf,
    pub id: AtomicU64,
    pub changed_page_id: AtomicU64,
    pub rotate_after_commit: AtomicBool,
    pub next_graphql_reply: Mutex<Option<serde_json::Value>>,
    pub canonical: Mutex<String>,
    pub contents_denied: AtomicBool,
    pub empty: AtomicBool,
    pub commit_error: Mutex<Option<String>>,
    pub git_reject_until_mint: AtomicU64,
    pub backend_denied: AtomicBool,
    pub token_fail: AtomicBool,
    pub unauthorized_once: AtomicBool,
    pub metadata_redirect: Mutex<Option<String>>,
    pub short_token: AtomicBool,
    pub installation_calls: AtomicU64,
    pub installation_lookups: AtomicU64,
    pub git_calls: AtomicU64,
    pub git_authenticated: AtomicU64,
    pub requests: Mutex<Vec<(String, String)>>,
    pub pr: AtomicBool,
    pub hold_git: AtomicBool,
    /// Answers `fetch` with a packfile section that only ever sends progress: a transfer that
    /// keeps moving bytes but never finishes.
    pub trickle_fetch: AtomicBool,
    /// Cuts the end off a `fetch` response, inside the pack's trailing checksum: every
    /// object arrives, then the transfer fails.
    pub truncate_fetch: AtomicBool,
    pub entered_git: tokio::sync::Notify,
    pub emitted_git_progress: tokio::sync::Notify,
    pub release_git: tokio::sync::Notify,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    pub async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let checkout = root.path().join("checkout");
        let remote = root.path().join("owner/repo.git");
        tokio::fs::create_dir_all(remote.parent().unwrap())
            .await
            .unwrap();
        git(
            root.path(),
            &["init", "-b", "main", checkout.to_str().unwrap()],
        )
        .await;
        git(
            &checkout,
            &["config", "user.email", "fixture@example.invalid"],
        )
        .await;
        git(&checkout, &["config", "user.name", "Fixture"]).await;
        tokio::fs::write(checkout.join("edit.txt"), "one\ntwo\nthree\n")
            .await
            .unwrap();
        tokio::fs::write(checkout.join("rename.txt"), "rename me\n")
            .await
            .unwrap();
        tokio::fs::write(checkout.join("delete.txt"), "delete me\n")
            .await
            .unwrap();
        git(&checkout, &["add", "."]).await;
        git(&checkout, &["commit", "-m", "initial"]).await;
        let base = git(&checkout, &["rev-parse", "HEAD"]).await;
        git(&checkout, &["checkout", "-b", "feature/name"]).await;
        tokio::fs::write(checkout.join("edit.txt"), "one\nchanged\nthree\n")
            .await
            .unwrap();
        git(&checkout, &["mv", "rename.txt", "renamed.txt"]).await;
        git(&checkout, &["rm", "delete.txt"]).await;
        tokio::fs::write(checkout.join("added.txt"), "new file\n")
            .await
            .unwrap();
        tokio::fs::write(checkout.join("binary.bin"), b"a\0b\xff")
            .await
            .unwrap();
        tokio::fs::write(checkout.join("large.txt"), vec![b'x'; 4096])
            .await
            .unwrap();
        git(&checkout, &["add", "."]).await;
        git(&checkout, &["commit", "-m", "feature"]).await;
        let feature = git(&checkout, &["rev-parse", "HEAD"]).await;
        // Diverge main: three-dot must not include this file or use current main as old content.
        git(&checkout, &["checkout", "main"]).await;
        tokio::fs::write(checkout.join("base-only.txt"), "base advanced\n")
            .await
            .unwrap();
        git(&checkout, &["add", "."]).await;
        git(&checkout, &["commit", "-m", "base advanced"]).await;
        git(
            root.path(),
            &[
                "clone",
                "--bare",
                checkout.to_str().unwrap(),
                remote.to_str().unwrap(),
            ],
        )
        .await;
        git(&remote, &["symbolic-ref", "HEAD", "refs/heads/main"]).await;
        git(&checkout, &["checkout", "feature/name"]).await;
        git(
            &checkout,
            &["remote", "add", "origin", "git@github.com:owner/repo.git"],
        )
        .await;
        tokio::fs::write(root.path().join("token"), TOKEN)
            .await
            .unwrap();
        let state = Arc::new(FixtureState {
            root: root.path().to_path_buf(),
            id: AtomicU64::new(42),
            changed_page_id: AtomicU64::new(0),
            rotate_after_commit: AtomicBool::new(false),
            next_graphql_reply: Mutex::new(None),
            canonical: Mutex::new("owner/repo".into()),
            contents_denied: AtomicBool::new(false),
            empty: AtomicBool::new(false),
            commit_error: Mutex::new(None),
            git_reject_until_mint: AtomicU64::new(0),
            backend_denied: AtomicBool::new(false),
            token_fail: AtomicBool::new(false),
            short_token: AtomicBool::new(false),
            unauthorized_once: AtomicBool::new(false),
            metadata_redirect: Mutex::new(None),
            installation_calls: AtomicU64::new(0),
            installation_lookups: AtomicU64::new(0),
            git_calls: AtomicU64::new(0),
            git_authenticated: AtomicU64::new(0),
            requests: Mutex::new(Vec::new()),
            pr: AtomicBool::new(false),
            hold_git: AtomicBool::new(false),
            trickle_fetch: AtomicBool::new(false),
            truncate_fetch: AtomicBool::new(false),
            entered_git: tokio::sync::Notify::new(),
            emitted_git_progress: tokio::sync::Notify::new(),
            release_git: tokio::sync::Notify::new(),
        });
        let (url, server) = mock_github_server(state.clone()).await;
        Self {
            repo_name: RepoName::new("owner", "repo").unwrap(),
            root,
            checkout,
            remote,
            base,
            feature,
            url,
            state,
            server,
        }
    }

    pub fn config(&self, replica: &str) -> ServiceConfig {
        fixture_config(self.root.path().join(replica))
    }
    pub fn github(&self) -> Arc<Github> {
        fixture_github(self.root.path().join("token"), self.url.clone())
    }
    pub async fn service(&self, replica: &str) -> Arc<Service> {
        Service::new(self.config(replica), self.github())
            .await
            .unwrap()
    }
    pub fn repo(&self) -> RepoName {
        self.repo_name.clone()
    }
    pub fn local_config(&self, replica: &str) -> ServiceConfig {
        let mut config = self.config(replica);
        config.source_mode = SourceMode::ConfiguredLocal;
        config.local_repos.push(LocalRepo {
            repo: self.repo(),
            expected_id: 42,
            path: self.checkout.clone(),
        });
        config
    }
    pub async fn app_github(&self) -> Arc<Github> {
        self.app_github_with(Some(456)).await
    }
    /// `None` resolves the installation per repository through the mock lookup routes.
    pub async fn app_github_with(&self, installation_id: Option<u64>) -> Arc<Github> {
        let key = self.root.path().join("app-key.pem");
        tokio::fs::write(&key, include_bytes!("data/app-test-key.pem"))
            .await
            .unwrap();
        Github::with_endpoints(
            Backend::App {
                app_id: "123".into(),
                installation_id,
                private_key_file: key,
            },
            Endpoints::loopback_fixture(self.url.clone(), self.url.clone()).unwrap(),
        )
        .unwrap()
    }
    pub async fn comparison(&self, replica: &str) -> (Arc<Service>, Comparison) {
        let service = self.service(replica).await;
        let comparison = service.compare(request(self), 42).await.unwrap();
        (service, comparison)
    }
    pub async fn locked_service(
        &self,
        config: ServiceConfig,
    ) -> (Arc<Service>, harnx_review::cache::CacheHandle) {
        let service = Service::new(config, self.github()).await.unwrap();
        let comparison = service.compare(request(self), 42).await.unwrap();
        let (handle, _) = service
            .verified_snapshot(&comparison.snapshot, 42)
            .await
            .unwrap();
        (service, handle)
    }
    pub async fn push(&self) {
        git(
            &self.checkout,
            &[
                "push",
                "--force",
                self.remote.to_str().unwrap(),
                "HEAD:refs/heads/feature/name",
            ],
        )
        .await;
    }
}

/// The service configuration every fixture uses, rooted at `cache_root`. Separate worker
/// processes build theirs here too, so they match the parent's.
pub fn fixture_config(cache_root: PathBuf) -> ServiceConfig {
    ServiceConfig {
        public_base: Url::parse("http://127.0.0.1:8086/review/").unwrap(),
        cache_root,
        source_mode: SourceMode::GithubOnly,
        local_repos: Vec::new(),
        local_root: None,
        web_assets: None,
        limits: Limits {
            max_file_bytes: 1024,
            // Most tests drive one cold request to completion; `preparing` tests shorten this.
            prepare_wait: Duration::from_secs(120),
            failure_backoff: Duration::ZERO,
            ..Limits::default()
        },
        askpass: PathBuf::from(env!("CARGO_BIN_EXE_harnx-review")),
    }
}

pub fn fixture_github(token: PathBuf, url: Url) -> Arc<Github> {
    Github::with_endpoints(
        Backend::PatFile(token),
        Endpoints::loopback_fixture(url.clone(), url).unwrap(),
    )
    .unwrap()
}

/// Backdates a repository's shared LRU marker, which eviction and the idle TTL read.
pub fn set_last_used(repository: &Path, when: std::time::SystemTime) {
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(repository.join("harnx-review-used"))
        .unwrap()
        .set_modified(when)
        .unwrap();
}

pub async fn git(path: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(path)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}

fn bearer(headers: &axum::http::HeaderMap) -> &str {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("")
}
fn record(state: &FixtureState, request: &Request) {
    state.requests.lock().unwrap().push((
        request.uri().to_string(),
        bearer(request.headers()).to_owned(),
    ));
}
async fn metadata(State(state): State<Arc<FixtureState>>, request: Request) -> Response {
    record(&state, &request);
    if state.unauthorized_once.swap(false, Ordering::SeqCst) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if let Some(target) = state.metadata_redirect.lock().unwrap().take() {
        return (StatusCode::MOVED_PERMANENTLY, [(header::LOCATION, target)]).into_response();
    }
    if state.backend_denied.load(Ordering::SeqCst) && bearer(request.headers()) != "user-token" {
        return StatusCode::FORBIDDEN.into_response();
    }
    Json(json!({"id":state.id.load(Ordering::SeqCst), "full_name": *state.canonical.lock().unwrap(), "default_branch":"main"})).into_response()
}
async fn commit(State(state): State<Arc<FixtureState>>, request: Request) -> Response {
    record(&state, &request);
    if state.contents_denied.load(Ordering::SeqCst) || bearer(request.headers()) == "metadata-only"
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if state.empty.load(Ordering::SeqCst) {
        return StatusCode::CONFLICT.into_response();
    }
    let reference = request.uri().path().split("/commits/").nth(1).unwrap();
    let decoded = percent_encoding::percent_decode_str(reference)
        .decode_utf8()
        .unwrap();
    if decoded != "main" {
        if let Some(message) = state.commit_error.lock().unwrap().as_ref() {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"message":message, "status":"422"})),
            )
                .into_response();
        }
    }
    if state.rotate_after_commit.load(Ordering::SeqCst) {
        tokio::fs::write(state.root.join("token"), ROTATED_PAT)
            .await
            .unwrap();
    }
    crate::github_objects::get_commit(
        &state.root.join("owner/repo.git"),
        state.id.load(Ordering::SeqCst),
        &decoded,
    )
    .await
}
async fn graphql(State(state): State<Arc<FixtureState>>, request: Request) -> Response {
    record(&state, &request);
    if state.rotate_after_commit.load(Ordering::SeqCst) && bearer(request.headers()) != ROTATED_PAT
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let bytes = to_bytes(request.into_body(), 8192).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    if let Some(reply) = state.next_graphql_reply.lock().unwrap().take() {
        return Json(reply).into_response();
    }
    let changed = state.changed_page_id.load(Ordering::SeqCst);
    let id = if !body["variables"]["after"].is_null() && changed != 0 {
        changed
    } else {
        state.id.load(Ordering::SeqCst)
    };
    crate::github_objects::graphql(&state.root.join("owner/repo.git"), id, &body)
        .await
        .into_response()
}
async fn pulls(State(state): State<Arc<FixtureState>>, request: Request) -> Response {
    record(&state, &request);
    if state.pr.load(Ordering::SeqCst) {
        Json(json!([{"number":7,"state":"open","base":{"repo":{"id":state.id.load(Ordering::SeqCst)}}}])).into_response()
    } else {
        Json(json!([])).into_response()
    }
}
async fn installation(State(state): State<Arc<FixtureState>>, request: Request) -> Response {
    state.installation_calls.fetch_add(1, Ordering::SeqCst);
    let auth = bearer(request.headers());
    assert_eq!(auth.split('.').count(), 3, "App authorization must be JWT");
    if state.token_fail.load(Ordering::SeqCst) {
        return (
            StatusCode::UNAUTHORIZED,
            "do not expose response token sentinel",
        )
            .into_response();
    }
    let seconds = if state.short_token.load(Ordering::SeqCst) {
        10
    } else {
        3600
    };
    (StatusCode::CREATED, Json(json!({"token":TOKEN,"expires_at":(chrono::Utc::now()+chrono::Duration::seconds(seconds)).to_rfc3339()}))).into_response()
}

async fn installation_lookup(State(state): State<Arc<FixtureState>>, request: Request) -> Response {
    assert_eq!(
        bearer(request.headers()).split('.').count(),
        3,
        "installation lookup must use the App JWT"
    );
    state.installation_lookups.fetch_add(1, Ordering::SeqCst);
    Json(json!({"id": 456})).into_response()
}

async fn git_http(State(state): State<Arc<FixtureState>>, request: Request) -> Response {
    state.git_calls.fetch_add(1, Ordering::SeqCst);
    let expected = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{TOKEN}"))
    );
    if request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        != Some(&expected)
        || state.installation_calls.load(Ordering::SeqCst)
            < state.git_reject_until_mint.load(Ordering::SeqCst)
    {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Basic realm=\"fixture\"")],
            "authenticate",
        )
            .into_response();
    }
    state.git_authenticated.fetch_add(1, Ordering::SeqCst);
    if state.hold_git.load(Ordering::SeqCst) {
        let release = state.release_git.notified();
        state.entered_git.notify_one();
        release.await;
    }
    let path = request.uri().path();
    let Some((_, suffix)) = path.split_once(".git/") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let path_info = format!("/owner/repo.git/{suffix}");
    let mut command = Command::new("git");
    command.arg("http-backend").env_clear();
    for key in ["PATH", "SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(v) = std::env::var_os(key) {
            command.env(key, v);
        }
    }
    command
        .env("GIT_PROJECT_ROOT", &state.root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("PATH_INFO", path_info)
        .env("REQUEST_METHOD", request.method().as_str())
        .env("QUERY_STRING", request.uri().query().unwrap_or(""))
        .env(
            "CONTENT_TYPE",
            request
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|h| h.to_str().ok())
                .unwrap_or(""),
        )
        .env(
            "HTTP_GIT_PROTOCOL",
            request
                .headers()
                .get("git-protocol")
                .and_then(|h| h.to_str().ok())
                .unwrap_or(""),
        )
        .env("REMOTE_USER", "fixture")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let body = to_bytes(request.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let fetch = body.windows(13).any(|w| w == b"command=fetch");
    if state.trickle_fetch.load(Ordering::SeqCst) && fetch {
        return trickle(state);
    }
    command.env("CONTENT_LENGTH", body.len().to_string());
    let mut child = command.spawn().unwrap();
    child.stdin.take().unwrap().write_all(&body).await.unwrap();
    let output = child.wait_with_output().await.unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let boundary = output
        .stdout
        .windows(4)
        .position(|b| b == b"\r\n\r\n")
        .unwrap();
    let headers = std::str::from_utf8(&output.stdout[..boundary]).unwrap();
    let mut response = Response::builder();
    for line in headers.lines() {
        let (name, value) = line.split_once(':').unwrap();
        if name.eq_ignore_ascii_case("status") {
            response = response.status(
                value
                    .trim()
                    .split(' ')
                    .next()
                    .unwrap()
                    .parse::<u16>()
                    .unwrap(),
            );
        } else {
            response = response.header(name, value.trim());
        }
    }
    let mut payload = output.stdout[boundary + 4..].to_vec();
    truncate(&state, fetch, &mut payload);
    response.body(Body::from(payload)).unwrap()
}

/// Cuts a fetch response inside the pack's trailing checksum when `truncate_fetch` asks.
fn truncate(state: &FixtureState, fetch: bool, payload: &mut Vec<u8>) {
    if !fetch || !state.truncate_fetch.load(Ordering::SeqCst) {
        return;
    }
    assert!(payload.ends_with(b"0000"), "not a complete fetch response");
    payload.truncate(payload.len() - 14);
}

fn trickle(state: Arc<FixtureState>) -> Response {
    fn pkt(payload: &[u8]) -> axum::body::Bytes {
        let mut line = format!("{:04x}", payload.len() + 4).into_bytes();
        line.extend_from_slice(payload);
        line.into()
    }
    let progress = futures_util::stream::unfold((0u64, state), |(n, state)| async move {
        if n > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let line = if n == 0 {
            pkt(b"packfile\n")
        } else {
            pkt(format!("\x02Receiving objects: {n}{}\r", " ".repeat(64)).as_bytes())
        };
        if n == 1 {
            state.emitted_git_progress.notify_one();
        }
        Some((Ok::<_, std::io::Error>(line), (n + 1, state)))
    });
    Response::builder()
        .header(header::CONTENT_TYPE, "application/x-git-upload-pack-result")
        .body(Body::from_stream(progress))
        .unwrap()
}

async fn compare_base(State(state): State<Arc<FixtureState>>, request: Request) -> Response {
    record(&state, &request);
    let range = request.uri().path().split("/compare/").nth(1).unwrap();
    github_compare(
        &state.root.join("owner/repo.git"),
        state.id.load(Ordering::SeqCst),
        range,
    )
    .await
}

/// GitHub's compare answer for `base...head` in `remote`: the last `merge-base --all` result,
/// or GitHub's 404 for unrelated histories.
pub async fn github_compare(remote: &Path, id: u64, range: &str) -> Response {
    let (base, head) = range.split_once("...").unwrap();
    let output = Command::new("git")
        .arg("-C")
        .arg(remote)
        .args(["merge-base", "--all", base, head])
        .output()
        .await
        .unwrap();
    let output = String::from_utf8(output.stdout).unwrap();
    let Some(selected) = output.lines().last() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"message": format!("No common ancestor between {base} and {head}.")})),
        )
            .into_response();
    };
    Json(json!({"merge_base_commit":crate::github_objects::commit(id, selected)})).into_response()
}

impl Fixture {
    /// Rewrites `main` and `feature/name` as a criss-cross merge: two best common ancestors.
    /// Returns the new main and feature tips and the ancestor GitHub's compare picks.
    pub async fn push_criss_cross(&self) -> (String, String, String) {
        let tree = git(
            &self.checkout,
            &["rev-parse", &format!("{}^{{tree}}", self.base)],
        )
        .await;
        let commit = |parents: Vec<String>, message: &'static str| {
            let mut args = vec!["commit-tree".to_owned(), tree.clone()];
            for parent in parents {
                args.extend(["-p".to_owned(), parent]);
            }
            args.extend(["-m".to_owned(), message.to_owned()]);
            async move {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                git(&self.checkout, &args).await
            }
        };
        let a = commit(vec![self.base.clone()], "side a").await;
        let b = commit(vec![self.base.clone()], "side b").await;
        let left = commit(vec![a.clone(), b.clone()], "left merge").await;
        let right = commit(vec![b, a], "right merge").await;
        git(
            &self.checkout,
            &[
                "push",
                "--force",
                self.remote.to_str().unwrap(),
                &format!("{left}:refs/heads/main"),
                &format!("{right}:refs/heads/feature/name"),
            ],
        )
        .await;
        let candidates = git(&self.remote, &["merge-base", "--all", &left, &right]).await;
        assert_eq!(candidates.lines().count(), 2);
        let expected = candidates.lines().last().unwrap().to_owned();
        (left, right, expected)
    }
}

pub(super) fn request(fixture: &Fixture) -> CompareRequest {
    CompareRequest {
        repo: fixture.repo(),
        repo_id: None,
        base: Some("main".into()),
        merge_base_sha: None,
        head: "feature/name".into(),
        source: Source::Github,
        base_label: None,
        head_label: None,
    }
}
pub(super) fn file(comparison: &Comparison, path: &str) -> FileRequest {
    FileRequest {
        snapshot: comparison.snapshot.clone(),
        file: comparison
            .files
            .iter()
            .find(|f| f.path() == path)
            .unwrap()
            .clone(),
    }
}

async fn mock_github_server(state: Arc<FixtureState>) -> (Url, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route("/repos/{owner}/{repo}", get(metadata))
        .route("/graphql", post(graphql))
        .route("/repos/{owner}/{repo}/commits/{*reference}", get(commit))
        .route("/repos/{owner}/{repo}/pulls", get(pulls))
        .route("/repos/{owner}/{repo}/compare/{range}", get(compare_base))
        .route("/app/installations/{id}/access_tokens", post(installation))
        .route(
            "/repos/{owner}/{repo}/installation",
            get(installation_lookup),
        )
        .route("/repositories/{id}/installation", get(installation_lookup))
        .fallback(git_http)
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (url, server)
}

pub(super) async fn advance_feature(f: &Fixture) -> String {
    tokio::fs::write(f.checkout.join("edit.txt"), "one\nadvanced\nthree\n")
        .await
        .unwrap();
    git(&f.checkout, &["commit", "-am", "advance"]).await;
    f.push().await;
    git(&f.checkout, &["rev-parse", "HEAD"]).await
}
