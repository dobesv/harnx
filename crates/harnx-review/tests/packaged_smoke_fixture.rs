// SPDX-License-Identifier: MIT OR Apache-2.0

use std::{
    collections::{BTreeSet, HashMap},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{ExitCode, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use axum::{
    body::{to_bytes, Body},
    extract::{Request, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::{any, get, post},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::Utc;
use harnx_credentials::Keyring;
use harnx_review::{
    auth::{
        config::{AuthConfig, OAuthEndpoints, OAuthProvider},
        machine::{MachineGrant, MachineScope},
        Auth, AuthOptions,
    },
    config::{Limits, ServiceConfig, SourceMode},
    github::{Backend, Endpoints, Github},
    reviews::{api::ReviewApi, ReviewPolicy, ReviewStore},
    Service,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::process::Command;
use url::Url;

const TOKEN: &str = "fixture-service-token";
const MACHINE_KEY: &str = "test-machine-key-with-at-least-32-random-bytes";
const CLIENT_SECRET: &str = "test-oauth-client-secret-marker";
const ACCESS_TOKEN: &str = "user-access-secret-marker";
const REFRESH_TOKEN: &str = "rotating-refresh-secret-marker";

#[derive(Clone)]
struct MockPr {
    number: u64,
    state: String,
}

struct MockState {
    remote: PathBuf,
    codes: Mutex<HashMap<String, (String, u64)>>,
    next_user_id: AtomicU64,
    pr: Mutex<Option<MockPr>>,
    commit_sha: Mutex<String>,
}

struct ReplicaNode {
    url: String,
    cache_dir: PathBuf,
    _store: Arc<ReviewStore>,
    _server: tokio::task::JoinHandle<()>,
}

#[derive(Clone)]
struct ProxyState {
    client: reqwest::Client,
    replica_a_url: String,
    replica_b_url: String,
    cache_a: PathBuf,
    cache_b: PathBuf,
    active_replica: Arc<AtomicUsize>,
    mock: Arc<MockState>,
    base_sha: String,
    _git_server: Arc<tokio::task::JoinHandle<()>>,
    _mock_server: Arc<tokio::task::JoinHandle<()>>,
}

fn main() -> ExitCode {
    if let Some(code) = harnx_review::git::askpass() {
        return code;
    }
    if !std::env::args().any(|arg| arg == "--web-assets") {
        return ExitCode::SUCCESS;
    }

    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(anyhow::Error::from)
        .and_then(|rt| rt.block_on(run()));

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("packaged_smoke_fixture error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn build_fixture_auth_config(
    nats_url: String,
    keyring_file: PathBuf,
    client_secret_file: PathBuf,
) -> AuthConfig {
    AuthConfig {
        nats_url,
        nats_credentials_file: None,
        nats_tls: None,
        nats_ignore_discovered_servers: None,
        nats_tls_ca: None,
        nats_tls_cert: None,
        nats_tls_key: None,
        nats_replicas: 1,
        keyring_file,
        client_secret_file,
        provider: OAuthProvider::OAuthApp,
        client_id: "test-client-id".into(),
        machines: vec![MachineGrant {
            principal: "review-bot".into(),
            token_sha256: sha256_hex(MACHINE_KEY),
            repo_ids: BTreeSet::from([42]),
            scopes: BTreeSet::from([
                MachineScope::Read,
                MachineScope::Reply,
                MachineScope::Resolve,
            ]),
            expires_at: Utc::now() + chrono::Duration::hours(2),
        }],
    }
}

async fn run() -> anyhow::Result<()> {
    let web_assets = parse_web_assets_arg()?;
    let root = tempfile::tempdir()?;
    let broker = harnx_test_bins::spawn_nats_server()
        .await?
        .ok_or_else(|| anyhow::anyhow!("pinned nats-server required on PATH"))?;
    let nats_url = broker.url().to_owned();
    let js = async_nats::jetstream::new(async_nats::connect(&nats_url).await?);

    let remote = root.path().join("remote.git");
    let work = root.path().join("work");
    let (base_sha, feature_sha) = init_git_remote(&remote, &work).await?;
    let (git_url, git_server) = serve_git_http(remote.clone()).await?;

    let mock_state = Arc::new(MockState {
        remote: remote.clone(),
        codes: Mutex::new(HashMap::new()),
        next_user_id: AtomicU64::new(7),
        pr: Mutex::new(None),
        commit_sha: Mutex::new(feature_sha.clone()),
    });
    let (mock_origin, mock_server) = serve_mock_github(mock_state.clone()).await?;

    let key = Keyring::generate_key_file()?;
    let keyring_file = root.path().join("keyring.json");
    tokio::fs::write(&keyring_file, key.expose()).await?;
    let oauth_secret_file = root.path().join("oauth-secret");
    tokio::fs::write(&oauth_secret_file, CLIENT_SECRET).await?;
    let token_file = root.path().join("github-token");
    tokio::fs::write(&token_file, TOKEN).await?;

    let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let proxy_addr: SocketAddr = proxy_listener.local_addr()?;
    let proxy_url = format!("http://{proxy_addr}");
    let public_base = Url::parse(&format!("{proxy_url}/review/"))?;
    let auth_config = build_fixture_auth_config(nats_url, keyring_file, oauth_secret_file);

    let replica_deps = ReplicaDeps {
        root: root.path(),
        auth_config: &auth_config,
        js: &js,
        token_file: &token_file,
        mock_origin: &mock_origin,
        git_url: &git_url,
        public_base: &public_base,
        web_assets: &web_assets,
    };
    let replica_a = spawn_replica("replica-a", &replica_deps).await?;
    let replica_b = spawn_replica("replica-b", &replica_deps).await?;

    let proxy_client = reqwest::Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(120))
        .build()?;

    println!(
        "READY {}",
        json!({
            "proxy_url": proxy_url,
            "public_base": public_base.as_str(),
            "compare_url": format!("{proxy_url}/review/owner/repo/compare/main...feature/name"),
            "replica_a_url": replica_a.url,
            "replica_b_url": replica_b.url,
            "base_sha": base_sha,
            "feature_sha": feature_sha,
        })
    );

    let proxy_state = ProxyState {
        client: proxy_client,
        replica_a_url: replica_a.url,
        replica_b_url: replica_b.url,
        cache_a: replica_a.cache_dir,
        cache_b: replica_b.cache_dir,
        active_replica: Arc::new(AtomicUsize::new(0)),
        mock: mock_state,
        base_sha,
        _git_server: Arc::new(git_server),
        _mock_server: Arc::new(mock_server),
    };

    let proxy_app = Router::new()
        .route("/__fixture/health", get(fixture_health))
        .route("/__fixture/switch", post(fixture_switch))
        .route("/__fixture/next-user", post(fixture_next_user))
        .route("/__fixture/set-pr", post(fixture_set_pr))
        .route("/__fixture/push-new-commit", post(fixture_push_new_commit))
        .route(
            "/__fixture/force-push-and-gc",
            post(fixture_force_push_and_gc),
        )
        .route("/__fixture/run-client", post(fixture_run_client))
        .route("/__fixture/run-waiter", post(fixture_run_waiter))
        .fallback(any(proxy_forward))
        .with_state(proxy_state);

    axum::serve(proxy_listener, proxy_app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    drop(broker);
    Ok(())
}

fn parse_web_assets_arg() -> anyhow::Result<PathBuf> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--web-assets" {
            let value = args
                .next()
                .ok_or_else(|| anyhow::anyhow!("--web-assets requires a directory path"))?;
            let path = PathBuf::from(value);
            if !path.join("index.html").is_file() {
                anyhow::bail!("missing index.html in {}", path.display());
            }
            return Ok(path);
        }
    }
    anyhow::bail!("usage: packaged_smoke_fixture --web-assets <dir>")
}

struct ReplicaDeps<'a> {
    root: &'a Path,
    auth_config: &'a AuthConfig,
    js: &'a async_nats::jetstream::Context,
    token_file: &'a Path,
    mock_origin: &'a Url,
    git_url: &'a Url,
    public_base: &'a Url,
    web_assets: &'a Path,
}

async fn spawn_replica(name: &str, deps: &ReplicaDeps<'_>) -> anyhow::Result<ReplicaNode> {
    let auth_config = deps.auth_config;
    let github = Github::with_endpoints(
        Backend::PatFile(deps.token_file.to_path_buf()),
        Endpoints::loopback_fixture(deps.mock_origin.clone(), deps.git_url.clone())?,
    )?;
    let auth = Auth::open(
        AuthConfig {
            nats_url: auth_config.nats_url.clone(),
            nats_credentials_file: None,
            nats_tls: None,
            nats_ignore_discovered_servers: None,
            nats_tls_ca: None,
            nats_tls_cert: None,
            nats_tls_key: None,
            nats_replicas: 1,
            keyring_file: auth_config.keyring_file.clone(),
            provider: auth_config.provider,
            client_id: auth_config.client_id.clone(),
            client_secret_file: auth_config.client_secret_file.clone(),
            machines: auth_config.machines.clone(),
        },
        deps.js,
        github.clone(),
        deps.public_base.clone(),
        AuthOptions {
            policy: Default::default(),
            endpoints: OAuthEndpoints::loopback_fixture(deps.mock_origin.clone())?,
        },
    )
    .await?;

    let store = ReviewStore::open(deps.js, 1, ReviewPolicy::default()).await?;
    let cache_dir = deps.root.join(name);
    let service_config = ServiceConfig {
        public_base: deps.public_base.clone(),
        cache_root: cache_dir.clone(),
        source_mode: SourceMode::GithubOnly,
        local_repos: Vec::new(),
        local_root: None,
        web_assets: Some(deps.web_assets.to_path_buf()),
        limits: Limits {
            fetch_interval: Duration::from_millis(0),
            ..Limits::default()
        },
        askpass: std::env::current_exe()?,
    };
    let service = Service::new(service_config, github).await?;
    let api = ReviewApi {
        service,
        auth,
        store: store.clone(),
    };
    let app = api.protected_router();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(ReplicaNode {
        url,
        cache_dir,
        _store: store,
        _server: server,
    })
}

async fn init_git_remote(remote: &Path, work: &Path) -> anyhow::Result<(String, String)> {
    run_git(None, &["init", "--bare", remote.to_str().unwrap()]).await?;
    run_git(None, &["init", work.to_str().unwrap()]).await?;
    run_git(Some(work), &["config", "user.name", "Fixture"]).await?;
    run_git(
        Some(work),
        &["config", "user.email", "fixture@example.test"],
    )
    .await?;
    run_git(Some(work), &["checkout", "-b", "main"]).await?;

    let mut lines: Vec<String> = (1..=45)
        .map(|i| format!("export function line_{i}(): number {{ return {i}; }}"))
        .collect();
    tokio::fs::write(work.join("src.ts"), format!("{}\n", lines.join("\n"))).await?;
    tokio::fs::write(work.join("keep.txt"), "unchanged\n").await?;
    tokio::fs::write(work.join("binary.bin"), [0_u8, 1, 2, 3, 255]).await?;
    run_git(Some(work), &["add", "."]).await?;
    run_git(Some(work), &["commit", "-m", "base"]).await?;
    let base_sha = run_git(Some(work), &["rev-parse", "HEAD"]).await?;
    run_git(
        Some(work),
        &["remote", "add", "origin", remote.to_str().unwrap()],
    )
    .await?;
    run_git(Some(work), &["push", "origin", "main"]).await?;

    run_git(Some(work), &["checkout", "-b", "feature/name"]).await?;
    lines[1] = "export function line_2(): number { return 200; }".into();
    lines[39] = "export function line_40(): number { return 400; }".into();
    tokio::fs::write(work.join("src.ts"), format!("{}\n", lines.join("\n"))).await?;
    tokio::fs::write(work.join("added.rs"), "pub fn added() -> u32 { 42 }\n").await?;
    tokio::fs::write(work.join("binary.bin"), [9_u8, 8, 7, 6, 0]).await?;
    run_git(Some(work), &["add", "."]).await?;
    run_git(Some(work), &["commit", "-m", "feature"]).await?;
    let feature_sha = run_git(Some(work), &["rev-parse", "HEAD"]).await?;
    run_git(Some(work), &["push", "origin", "feature/name"]).await?;
    run_git(Some(remote), &["symbolic-ref", "HEAD", "refs/heads/main"]).await?;

    Ok((base_sha, feature_sha))
}

async fn run_git(dir: Option<&Path>, args: &[&str]) -> anyhow::Result<String> {
    let mut cmd = Command::new("git");
    if let Some(dir) = dir {
        cmd.current_dir(dir);
    }
    let output = cmd.args(args).output().await?;
    if !output.status.success() {
        anyhow::bail!(
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

async fn serve_git_http(remote: PathBuf) -> anyhow::Result<(Url, tokio::task::JoinHandle<()>)> {
    let root = remote
        .parent()
        .ok_or_else(|| anyhow::anyhow!("remote has no parent"))?
        .to_path_buf();
    let app = Router::new()
        .route("/owner/repo.git/{*rest}", any(git_backend))
        .with_state(root);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = Url::parse(&format!("http://{}/", listener.local_addr()?))?;
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((url, handle))
}

async fn git_backend(State(root): State<PathBuf>, request: Request) -> Response {
    let auth_ok = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Basic "))
        .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .is_some_and(|creds| creds.ends_with(&format!(":{TOKEN}")));
    if !auth_ok {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Basic realm=\"git\"")],
            "auth required",
        )
            .into_response();
    }

    let method = request.method().as_str().to_owned();
    let uri = request.uri().clone();
    let query = uri.query().unwrap_or("").to_owned();
    let path_info = uri
        .path()
        .strip_prefix("/owner/repo.git")
        .unwrap_or("/")
        .to_owned();
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let body = to_bytes(request.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap_or_default();

    let mut cmd = Command::new("git");
    cmd.arg("http-backend")
        .env("GIT_PROJECT_ROOT", root.join("remote.git"))
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("REQUEST_METHOD", method)
        .env("PATH_INFO", path_info)
        .env("QUERY_STRING", query)
        .env("CONTENT_TYPE", content_type)
        .env("CONTENT_LENGTH", body.len().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = tokio::io::AsyncWriteExt::write_all(&mut stdin, &body).await;
    }
    let Ok(output) = child.wait_with_output().await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    parse_cgi_response(&output.stdout)
}

fn parse_cgi_response(raw: &[u8]) -> Response {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| (p, 4))
        .or_else(|| raw.windows(2).position(|w| w == b"\n\n").map(|p| (p, 2)));
    let Some((pos, skip)) = sep else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let head = String::from_utf8_lossy(&raw[..pos]);
    let body = raw[pos + skip..].to_vec();
    let mut status = StatusCode::OK;
    let mut headers = HeaderMap::new();
    for line in head.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let k_trim = k.trim();
            let v_trim = v.trim();
            if k_trim.eq_ignore_ascii_case("status") {
                if let Some(code) = v_trim
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse().ok())
                {
                    status = StatusCode::from_u16(code).unwrap_or(StatusCode::OK);
                }
            } else if let (Ok(name), Ok(val)) = (
                header::HeaderName::from_bytes(k_trim.as_bytes()),
                header::HeaderValue::from_str(v_trim),
            ) {
                headers.append(name, val);
            }
        }
    }
    (status, headers, body).into_response()
}

async fn serve_mock_github(
    state: Arc<MockState>,
) -> anyhow::Result<(Url, tokio::task::JoinHandle<()>)> {
    let app = Router::new()
        .route("/login/oauth/authorize", get(oauth_authorize))
        .route("/login/oauth/access_token", post(oauth_token))
        .route("/user", get(gh_user))
        .route("/repositories/{id}", get(gh_repo_by_id))
        .route("/repos/{owner}/{repo}", get(gh_repo))
        .route("/repos/{owner}/{repo}/commits/{*reference}", get(gh_commit))
        .route("/repos/{owner}/{repo}/pulls", get(gh_pulls))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = Url::parse(&format!("http://{}/", listener.local_addr()?))?;
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((url, handle))
}

#[derive(Deserialize)]
struct AuthorizeQuery {
    redirect_uri: String,
    state: String,
    code_challenge: String,
}

async fn oauth_authorize(
    State(state): State<Arc<MockState>>,
    axum::extract::Query(query): axum::extract::Query<AuthorizeQuery>,
) -> Response {
    let user_id = state.next_user_id.load(Ordering::SeqCst);
    let code = format!(
        "code-{user_id}-{}",
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    );
    state
        .codes
        .lock()
        .unwrap()
        .insert(code.clone(), (query.code_challenge, user_id));
    let Ok(mut redirect) = Url::parse(&query.redirect_uri) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    redirect
        .query_pairs_mut()
        .append_pair("state", &query.state)
        .append_pair("code", &code);
    Redirect::to(redirect.as_str()).into_response()
}

async fn oauth_token(State(state): State<Arc<MockState>>, request: Request) -> Response {
    let bytes = to_bytes(request.into_body(), 32768)
        .await
        .unwrap_or_default();
    let fields: HashMap<_, _> = url::form_urlencoded::parse(&bytes).into_owned().collect();
    if fields.get("client_id").map(String::as_str) != Some("test-client-id")
        || fields.get("client_secret").map(String::as_str) != Some(CLIENT_SECRET)
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(code) = fields.get("code") else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some((challenge, user_id)) = state.codes.lock().unwrap().remove(code) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let verifier = fields
        .get("code_verifier")
        .map(String::as_str)
        .unwrap_or("");
    if URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) != challenge {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({
        "access_token": format!("{ACCESS_TOKEN}-{user_id}-0"),
        "token_type": "bearer",
        "scope": "repo",
        "expires_in": 3600,
        "refresh_token": REFRESH_TOKEN,
        "refresh_token_expires_in": 86400,
    }))
    .into_response()
}

fn bearer_token(headers: &HeaderMap) -> &str {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .unwrap_or("")
}

async fn gh_user(headers: HeaderMap) -> Response {
    let token = bearer_token(&headers);
    let id = token
        .strip_prefix(&format!("{ACCESS_TOKEN}-"))
        .and_then(|s| s.split('-').next())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(7);
    let login = if id == 7 { "alice" } else { "bob" };
    Json(json!({ "id": id, "login": login })).into_response()
}

async fn gh_repo_by_id(axum::extract::Path(id): axum::extract::Path<u64>) -> Response {
    if id != 42 {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(json!({ "id": 42, "full_name": "owner/repo", "default_branch": "main" })).into_response()
}

async fn gh_repo() -> Response {
    Json(json!({ "id": 42, "full_name": "owner/repo", "default_branch": "main" })).into_response()
}

async fn gh_commit(
    State(state): State<Arc<MockState>>,
    axum::extract::Path((_owner, _repo, reference)): axum::extract::Path<(String, String, String)>,
) -> Response {
    let decoded = percent_encoding::percent_decode_str(&reference)
        .decode_utf8_lossy()
        .into_owned();
    let check = Command::new("git")
        .current_dir(&state.remote)
        .args(["cat-file", "-e", &format!("{decoded}^{{commit}}")])
        .status()
        .await;
    let resolved_branch = Command::new("git")
        .current_dir(&state.remote)
        .args(["rev-parse", "--verify", &format!("refs/heads/{decoded}")])
        .output()
        .await;
    if check.is_ok_and(|s| s.success()) {
        return Json(json!({ "sha": state.commit_sha.lock().unwrap().clone() })).into_response();
    }
    if let Ok(out) = resolved_branch {
        if out.status.success() {
            let sha = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            return Json(json!({ "sha": sha })).into_response();
        }
    }
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({ "message": format!("No commit found for SHA: {decoded}") })),
    )
        .into_response()
}

async fn gh_pulls(State(state): State<Arc<MockState>>) -> Response {
    let guard = state.pr.lock().unwrap();
    match &*guard {
        Some(pr) => Json(json!([{ "number": pr.number, "state": pr.state }])).into_response(),
        None => Json(json!([])).into_response(),
    }
}

fn is_forwarded_request_header(name: &str) -> bool {
    !matches!(
        name,
        "host"
            | "content-length"
            | "connection"
            | "keep-alive"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "upgrade"
    )
}

async fn proxy_forward(State(state): State<ProxyState>, request: Request) -> Response {
    let active = state.active_replica.load(Ordering::SeqCst);
    let upstream = if active == 0 {
        &state.replica_a_url
    } else {
        &state.replica_b_url
    };
    let path_and_query = request
        .uri()
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or("/");
    let target_url = format!("{upstream}{path_and_query}");
    let method = request.method().clone();
    let req_headers = request.headers().clone();
    let body_bytes = match to_bytes(request.into_body(), 8 * 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
    };

    let mut req = state.client.request(method.clone(), &target_url);
    for (name, value) in &req_headers {
        if is_forwarded_request_header(name.as_str()) {
            req = req.header(name, value);
        }
    }
    if !body_bytes.is_empty() {
        req = req.body(body_bytes);
    }

    let upstream_resp = match req.send().await {
        Ok(resp) => resp,
        Err(err) => {
            eprintln!("proxy_forward upstream error ({method} {target_url}): {err:#}");
            return StatusCode::BAD_GATEWAY.into_response();
        }
    };

    let status = upstream_resp.status();
    let mut headers = HeaderMap::new();
    for (name, value) in upstream_resp.headers() {
        if name != header::TRANSFER_ENCODING && name != header::CONTENT_LENGTH {
            headers.append(name, value.clone());
        }
    }
    let stream = upstream_resp.bytes_stream();
    (status, headers, Body::from_stream(stream)).into_response()
}

async fn fixture_health(State(state): State<ProxyState>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "active_replica": if state.active_replica.load(Ordering::SeqCst) == 0 { "a" } else { "b" },
        "replica_a_url": state.replica_a_url,
        "replica_b_url": state.replica_b_url,
        "base_sha": state.base_sha,
        "feature_sha": state.mock.commit_sha.lock().unwrap().clone(),
    }))
}

#[derive(Deserialize)]
struct SwitchRequest {
    replica: String,
}

async fn fixture_switch(
    State(state): State<ProxyState>,
    Json(req): Json<SwitchRequest>,
) -> Result<Json<Value>, StatusCode> {
    let idx = match req.replica.as_str() {
        "a" => 0,
        "b" => 1,
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    state.active_replica.store(idx, Ordering::SeqCst);
    Ok(Json(json!({ "active_replica": req.replica })))
}

#[derive(Deserialize)]
struct NextUserRequest {
    user_id: u64,
}

async fn fixture_next_user(
    State(state): State<ProxyState>,
    Json(req): Json<NextUserRequest>,
) -> Json<Value> {
    state.mock.next_user_id.store(req.user_id, Ordering::SeqCst);
    Json(json!({ "user_id": req.user_id }))
}

#[derive(Deserialize)]
struct SetPrRequest {
    pr: Option<SetPrItem>,
}

#[derive(Deserialize)]
struct SetPrItem {
    number: u64,
    state: String,
}

async fn fixture_set_pr(
    State(state): State<ProxyState>,
    Json(req): Json<SetPrRequest>,
) -> Json<Value> {
    *state.mock.pr.lock().unwrap() = req.pr.map(|p| MockPr {
        number: p.number,
        state: p.state,
    });
    Json(json!({ "ok": true }))
}

fn work_dir(state: &ProxyState) -> Result<PathBuf, StatusCode> {
    state
        .mock
        .remote
        .parent()
        .map(|p| p.join("work"))
        .ok_or(StatusCode::INTERNAL_SERVER_ERROR)
}

async fn commit_work_file(work: &Path, file: &str, message: &str) -> Result<String, StatusCode> {
    run_git(Some(work), &["add", file])
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    run_git(Some(work), &["commit", "-m", message])
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    run_git(Some(work), &["rev-parse", "HEAD"])
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

async fn fixture_push_new_commit(
    State(state): State<ProxyState>,
) -> Result<Json<Value>, StatusCode> {
    let work = work_dir(&state)?;
    let current = tokio::fs::read_to_string(work.join("src.ts"))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let updated = format!("{current}export const extra_line = 999;\n");
    tokio::fs::write(work.join("src.ts"), updated)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let sha = commit_work_file(&work, "src.ts", "second feature commit").await?;
    run_git(Some(&work), &["push", "origin", "feature/name"])
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    *state.mock.commit_sha.lock().unwrap() = sha.clone();
    Ok(Json(json!({ "feature_sha": sha })))
}

async fn fixture_force_push_and_gc(
    State(state): State<ProxyState>,
) -> Result<Json<Value>, StatusCode> {
    let work = work_dir(&state)?;
    run_git(Some(&work), &["reset", "--hard", &state.base_sha])
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    tokio::fs::write(work.join("rewritten.txt"), "force pushed\n")
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let new_sha = commit_work_file(&work, "rewritten.txt", "force pushed commit").await?;
    run_git(Some(&work), &["push", "--force", "origin", "feature/name"])
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let _ = run_git(
        Some(&state.mock.remote),
        &["reflog", "expire", "--expire=now", "--all"],
    )
    .await;
    let _ = run_git(Some(&state.mock.remote), &["gc", "--prune=now"]).await;
    for cache_dir in [&state.cache_a, &state.cache_b] {
        let _ = tokio::fs::remove_dir_all(cache_dir.join("42")).await;
    }
    *state.mock.commit_sha.lock().unwrap() = new_sha.clone();
    Ok(Json(json!({ "feature_sha": new_sha })))
}

fn replica_base_url(state: &ProxyState, replica: Option<&str>) -> String {
    let base = match replica {
        Some("b") => &state.replica_b_url,
        _ => &state.replica_a_url,
    };
    format!("{base}/review/")
}

#[derive(Deserialize)]
struct RunClientRequest {
    args: Vec<String>,
    stdin: Option<String>,
    replica: Option<String>,
}

async fn fixture_run_client(
    State(state): State<ProxyState>,
    Json(req): Json<RunClientRequest>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let base_url = replica_base_url(&state, req.replica.as_deref());
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/pantheon/scripts/harnx-review-client.py");
    let mut cmd = Command::new("python3");
    cmd.arg(script)
        .args(&req.args)
        .env("HARNX_REVIEW_BASE_URL", base_url)
        .env("HARNX_REVIEW_TOKEN", MACHINE_KEY)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if let Some(input) = req.stdin {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = tokio::io::AsyncWriteExt::write_all(&mut stdin, input.as_bytes()).await;
        }
    }
    let out = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output())
        .await
        .map_err(|_| (StatusCode::GATEWAY_TIMEOUT, "client timeout".into()))?
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({
        "status": out.status.code(),
        "stdout": String::from_utf8_lossy(&out.stdout),
        "stderr": String::from_utf8_lossy(&out.stderr),
    })))
}

#[derive(Deserialize)]
struct RunWaiterRequest {
    expected_sha: String,
    replica: Option<String>,
}

async fn fixture_run_waiter(
    State(state): State<ProxyState>,
    Json(req): Json<RunWaiterRequest>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let base_url = replica_base_url(&state, req.replica.as_deref());
    let tmp =
        tempfile::tempdir().map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let gh = tmp.path().join("gh");
    tokio::fs::write(&gh, "#!/bin/sh\n[ \"$1 $2\" = 'pr list' ] || exit 91\n")
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    let path = format!(
        "{}:{}",
        tmp.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/pantheon/scripts/wait-for-pr-stable.sh");
    let out = tokio::time::timeout(
        Duration::from_secs(30),
        Command::new("bash")
            .arg(script)
            .args([
                "--repo",
                "owner/repo",
                "--branch",
                "feature/name",
                "--expected-sha",
                &req.expected_sha,
                "--max-wait-seconds",
                "10",
            ])
            .env("HARNX_REVIEW_BASE_URL", base_url)
            .env("HARNX_REVIEW_TOKEN", MACHINE_KEY)
            .env("HARNX_WAIT_PR_POLL_SECONDS", "0.05")
            .env("PATH", path)
            .output(),
    )
    .await
    .map_err(|_| (StatusCode::GATEWAY_TIMEOUT, "waiter timeout".into()))?
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(json!({
        "status": out.status.code(),
        "stdout": String::from_utf8_lossy(&out.stdout),
        "stderr": String::from_utf8_lossy(&out.stderr),
    })))
}

fn sha256_hex(value: &str) -> String {
    Sha256::digest(value.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

async fn shutdown_signal() {
    let stop = Arc::new(AtomicBool::new(false));
    let _ = tokio::signal::ctrl_c().await;
    stop.store(true, Ordering::SeqCst);
}
