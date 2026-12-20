// SPDX-License-Identifier: MIT OR Apache-2.0

use std::{
    collections::HashMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::{ExitCode, Stdio},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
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
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine as _,
};
use chrono::Utc;
use harnx_blob_store::plans::{self, PlanDocument, PlanFrontMatter};
use harnx_core::cid_url::{CidUrl, PlanItem, SessionRef};
use harnx_credentials::Keyring;
use harnx_review::{
    access::AccessMode,
    auth::{
        config::{AuthConfig, OAuthEndpoints, OAuthProvider},
        Auth, AuthOptions,
    },
    config::{Limits, ServiceConfig, SourceMode},
    github::{Backend, Endpoints, Github},
    listener::Bounds,
    plan_source::{NatsPlanSource, PlanSource},
    reviews::{
        api::plan::{
            attachment::{self as plan_attachment, AttachmentState},
            AttachmentOrigin, PlanAccess,
        },
        ReviewPolicy, ReviewStore,
    },
    runtime, Service,
};
use serde::Deserialize;
use serde_json::{json, Value};
#[path = "support/fixture_cli.rs"]
mod fixture_cli;
#[path = "support/github_objects.rs"]
mod github_objects;
#[path = "support/review_agent.rs"]
mod review_agent;
use review_agent::ReviewAgent;
use sha2::{Digest, Sha256};
use tokio::process::Command;
use url::Url;

const TOKEN: &str = "fixture-service-token";
const CLIENT_SECRET: &str = "test-oauth-client-secret-marker";
const ACCESS_TOKEN: &str = "user-access-secret-marker";
const REFRESH_TOKEN: &str = "rotating-refresh-secret-marker";
/// The plan's owner: a namespaced agent, so attachment URLs carry `%2F` in the agent segment.
const PLAN_AGENT: &str = "pantheon/daedalus";
const PLAN_SESSION: &str = "ayHost";
const PLAN_SLUG: &str = "hosted-plan-e2e";
/// A 1x1 PNG, previewed cross-origin from the attachment host.
const PNG_ATTACHMENT: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
/// The attachment host: another loopback IP than the review host's 127.0.0.1, so attachments
/// load cross-site, with a path prefix the proxy must keep.
const ATTACHMENT_HOST: &str = "127.0.0.2";
const ATTACHMENT_PREFIX: &str = "review-files/";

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
    attachment_url: String,
    cache_dir: PathBuf,
    service: Arc<Service>,
    access: AccessMode,
    _store: Arc<ReviewStore>,
    _server: tokio::task::JoinHandle<()>,
    _attachment_server: tokio::task::JoinHandle<()>,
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
    agent_a: Arc<ReviewAgent>,
    agent_b: Arc<ReviewAgent>,
    plan_url: String,
    _git_server: Arc<tokio::task::JoinHandle<()>>,
    _mock_server: Arc<tokio::task::JoinHandle<()>>,
}

fn main() -> ExitCode {
    fixture_cli::run_fixture("packaged_smoke_fixture", run)
}

fn build_fixture_auth_config(keyring_file: PathBuf, client_secret_file: PathBuf) -> AuthConfig {
    AuthConfig {
        keyring_file,
        client_secret_file,
        provider: OAuthProvider::OAuthApp,
        client_id: "test-client-id".into(),
    }
}

async fn run(web_assets: PathBuf) -> anyhow::Result<()> {
    let root = fixture_cli::private_fixture_root()?;
    let broker = harnx_test_bins::spawn_nats_server()
        .await?
        .ok_or_else(|| anyhow::anyhow!("pinned nats-server required on PATH"))?;
    let nats_url = broker.url().to_owned();
    let js = async_nats::jetstream::new(async_nats::connect(&nats_url).await?);

    let remote = root.path().join("remote.git");
    let work = root.path().join("work");
    let (base_sha, feature_sha) = init_git_remote(&remote, &work).await?;
    let (git_url, git_server) = serve_git_http(remote.clone()).await?;

    let mock_state = new_mock_state(remote.clone(), feature_sha.clone());
    let (mock_origin, mock_server) = serve_mock_github(mock_state.clone()).await?;

    let (keyring_file, oauth_secret_file, token_file) = write_secret_files(root.path()).await?;

    let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let proxy_addr: SocketAddr = proxy_listener.local_addr()?;
    let proxy_url = format!("http://{proxy_addr}");
    let public_base = Url::parse(&format!("{proxy_url}/review/"))?;
    let attachment_listener = tokio::net::TcpListener::bind((ATTACHMENT_HOST, 0)).await?;
    let attachment_base = Url::parse(&format!(
        "http://{}/{ATTACHMENT_PREFIX}",
        attachment_listener.local_addr()?
    ))?;
    // The session endpoint as the browser reaches it, for the mockup's isolation probe.
    let session_url = public_base.join("api/auth/session")?;
    let auth_config = build_fixture_auth_config(keyring_file, oauth_secret_file);

    let replica_deps = ReplicaDeps {
        root: root.path(),
        auth_config: &auth_config,
        js: &js,
        token_file: &token_file,
        mock_origin: &mock_origin,
        git_url: &git_url,
        public_base: &public_base,
        attachment_base: &attachment_base,
        web_assets: &web_assets,
    };
    let replica_a = spawn_replica("replica-a", &replica_deps).await?;
    let replica_b = spawn_replica("replica-b", &replica_deps).await?;
    // Agent tool sessions next to each replica, so the smoke test drives reply and resolve
    // through the same tools an agent uses.
    let agent_a = start_agent(&nats_url, &replica_a).await?;
    let agent_b = start_agent(&nats_url, &replica_b).await?;

    let plan_url = seed_plan(&js, &session_url).await?;
    let proxy_client = build_proxy_client()?;
    let attachment_proxy = AttachmentProxy {
        client: proxy_client.clone(),
        upstreams: [
            replica_a.attachment_url.clone(),
            replica_b.attachment_url.clone(),
        ],
        active_replica: Arc::new(AtomicUsize::new(0)),
    };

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
            "plan_url": plan_url,
            "attachment_base": attachment_base.as_str(),
            "session_url": session_url.as_str(),
        })
    );

    let proxy_state = ProxyState {
        client: proxy_client,
        replica_a_url: replica_a.url,
        replica_b_url: replica_b.url,
        cache_a: replica_a.cache_dir,
        cache_b: replica_b.cache_dir,
        active_replica: Arc::clone(&attachment_proxy.active_replica),
        mock: mock_state,
        base_sha,
        agent_a,
        agent_b,
        plan_url,
        _git_server: Arc::new(git_server),
        _mock_server: Arc::new(mock_server),
    };

    let attachment_server = tokio::spawn(async move {
        let app = Router::new()
            .fallback(any(attachment_forward))
            .with_state(attachment_proxy);
        let _ = axum::serve(attachment_listener, app).await;
    });
    axum::serve(proxy_listener, proxy_router(proxy_state))
        .with_graceful_shutdown(fixture_cli::shutdown_signal())
        .await?;
    attachment_server.abort();

    drop(broker);
    Ok(())
}

/// A mockup that proves its script runs, tries to read the review session from its opaque
/// origin, and loads a sibling attachment by relative URL.
fn mockup_html(session_url: &Url, sibling: &str) -> String {
    let session = serde_json::to_string(session_url.as_str()).expect("serialize URL");
    format!(
        r#"<!doctype html><html><head><title>Hosted Mockup</title></head><body>
<h1>Hosted Mockup</h1>
<p id="script-ran">no</p>
<p id="session-read">pending</p>
<img id="sibling" src="./{sibling}" alt="Sibling attachment">
<script>
document.getElementById('script-ran').textContent = 'yes';
fetch({session}, {{ credentials: 'include' }})
  .then(function (r) {{ return r.text(); }})
  .then(
    function (t) {{ document.getElementById('session-read').textContent = 'read:' + t; }},
    function () {{ document.getElementById('session-read').textContent = 'blocked'; }}
  );
</script>
</body></html>
"#
    )
}

/// Stores a plan that references a PNG and an HTML mockup from the same agent session, and
/// returns the plan's URL.
async fn seed_plan(
    js: &async_nats::jetstream::Context,
    session_url: &Url,
) -> anyhow::Result<String> {
    let session = SessionRef::new(Some(PLAN_AGENT.into()), PLAN_SESSION.into())?;
    let index = CidUrl::Plan {
        session: session.clone(),
        slug: PLAN_SLUG.into(),
        item: PlanItem::Index,
    };
    let kv = harnx_blob_store::ensure_plans_bucket(js, 1).await?;
    let attachments = harnx_blob_store::create_or_open_attachments_bucket(js, 1).await?;
    let png = STANDARD.decode(PNG_ATTACHMENT)?;
    let png_hash = fixture_cli::sha256_hex(&png);
    let png_url = harnx_blob_store::media_cid_url(&session, &png_hash);
    harnx_blob_store::put_media(&attachments, &png_url, &png, "image/png").await?;
    let html = mockup_html(session_url, &png_hash);
    let html_url =
        harnx_blob_store::media_cid_url(&session, &fixture_cli::sha256_hex(html.as_bytes()));
    harnx_blob_store::put_media(&attachments, &html_url, html.as_bytes(), "text/html").await?;
    let doc = plans::serialize_plan(&PlanDocument {
        front: PlanFrontMatter {
            id: PLAN_SLUG.into(),
            title: Some("Hosted Plan E2E".into()),
            created_at: "2026-01-01T00:00:00Z".into(),
            ..Default::default()
        },
        body: format!(
            "# Hosted Plan E2E\n\nMockup: [Hosted Mockup]({html_url})\n\nScreen: [Screen]({png_url})\n"
        ),
    })?;
    plans::create_document(&kv, &index, &doc).await?;
    Ok(index.to_string())
}

fn new_mock_state(remote: PathBuf, feature_sha: String) -> Arc<MockState> {
    Arc::new(MockState {
        remote,
        codes: Mutex::new(HashMap::new()),
        next_user_id: AtomicU64::new(7),
        pr: Mutex::new(None),
        commit_sha: Mutex::new(feature_sha),
    })
}

fn build_proxy_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(120))
        .build()
}

async fn write_secret_files(root: &Path) -> anyhow::Result<(PathBuf, PathBuf, PathBuf)> {
    let key = Keyring::generate_key_file()?;
    let keyring_file = root.join("keyring.json");
    tokio::fs::write(&keyring_file, key.expose()).await?;
    let oauth_secret_file = root.join("oauth-secret");
    tokio::fs::write(&oauth_secret_file, CLIENT_SECRET).await?;
    let token_file = root.join("github-token");
    tokio::fs::write(&token_file, TOKEN).await?;
    Ok((keyring_file, oauth_secret_file, token_file))
}

async fn start_agent(nats_url: &str, replica: &ReplicaNode) -> anyhow::Result<Arc<ReviewAgent>> {
    let agent = ReviewAgent::start(
        nats_url,
        Arc::clone(&replica.service),
        replica.access.clone(),
        ReviewPolicy::default(),
    )
    .await?;
    Ok(Arc::new(agent))
}

fn proxy_router(state: ProxyState) -> Router {
    Router::new()
        .route("/__fixture/health", get(fixture_health))
        .route("/__fixture/switch", post(fixture_switch))
        .route("/__fixture/next-user", post(fixture_next_user))
        .route("/__fixture/set-pr", post(fixture_set_pr))
        .route("/__fixture/push-new-commit", post(fixture_push_new_commit))
        .route(
            "/__fixture/force-push-and-gc",
            post(fixture_force_push_and_gc),
        )
        .route("/__fixture/agent", post(fixture_agent))
        .route("/__fixture/link-plan", post(fixture_link_plan))
        .route("/__fixture/plan-feedback", post(fixture_plan_feedback))
        .fallback(any(proxy_forward))
        .with_state(state)
}

struct ReplicaDeps<'a> {
    root: &'a Path,
    auth_config: &'a AuthConfig,
    js: &'a async_nats::jetstream::Context,
    token_file: &'a Path,
    mock_origin: &'a Url,
    git_url: &'a Url,
    public_base: &'a Url,
    attachment_base: &'a Url,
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
            keyring_file: auth_config.keyring_file.clone(),
            provider: auth_config.provider,
            client_id: auth_config.client_id.clone(),
            client_secret_file: auth_config.client_secret_file.clone(),
        },
        deps.js,
        github.clone(),
        deps.public_base.clone(),
        AuthOptions {
            policy: Default::default(),
            endpoints: OAuthEndpoints::loopback_fixture(deps.mock_origin.clone())?,
            replicas: 1,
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
    let access = AccessMode::OAuth(auth);
    let plans: Arc<dyn PlanSource> = Arc::new(NatsPlanSource::new(deps.js.clone()));
    let plan_access = Arc::new(PlanAccess::new(AttachmentOrigin {
        base: Some(deps.attachment_base.clone()),
    }));
    let app = runtime::router(
        Arc::clone(&service),
        store.clone(),
        access.clone(),
        runtime::PlanRoutes {
            source: Arc::clone(&plans),
            access: plan_access,
        },
        &Bounds::default(),
    );
    // Each replica's own attachment listener, reached through the fixture's attachment host
    // the way an ingress forwards the attachment base to `--attachment-addr`.
    let attachments = plan_attachment::router(
        AttachmentState {
            store: store.clone(),
            plans,
            base_path: deps.attachment_base.path().to_owned(),
        },
        &Bounds::default(),
        None,
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let attachment_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let attachment_url = format!("http://{}", attachment_listener.local_addr()?);
    let attachment_server = tokio::spawn(async move {
        let _ = axum::serve(attachment_listener, attachments).await;
    });
    Ok(ReplicaNode {
        url,
        attachment_url,
        cache_dir,
        service,
        access,
        _store: store,
        _server: server,
        _attachment_server: attachment_server,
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
        .route("/graphql", post(graphql))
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
    github_objects::get_commit(&state.remote, 42, &reference).await
}

async fn graphql(State(state): State<Arc<MockState>>, Json(body): Json<Value>) -> Json<Value> {
    github_objects::graphql(&state.remote, 42, &body).await
}

async fn gh_pulls(State(state): State<Arc<MockState>>) -> Response {
    let guard = state.pr.lock().unwrap();
    match &*guard {
        Some(pr) => {
            Json(json!([{ "number": pr.number, "state": pr.state, "base": {"repo": {"id": 42}} }]))
                .into_response()
        }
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
    forward(&state.client, upstream, request).await
}

/// The attachment host's proxy: the active replica's attachment listener, path unchanged.
#[derive(Clone)]
struct AttachmentProxy {
    client: reqwest::Client,
    upstreams: [String; 2],
    active_replica: Arc<AtomicUsize>,
}

async fn attachment_forward(State(state): State<AttachmentProxy>, request: Request) -> Response {
    let upstream = &state.upstreams[state.active_replica.load(Ordering::SeqCst).min(1)];
    forward(&state.client, upstream, request).await
}

async fn forward(client: &reqwest::Client, upstream: &str, request: Request) -> Response {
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

    let mut req = client.request(method.clone(), &target_url);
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

#[derive(Deserialize)]
struct AgentRequest {
    /// `feedback`, `reply` or `resolve`.
    tool: String,
    head_sha: String,
    #[serde(default)]
    args: Value,
    replica: Option<String>,
}

/// Calls an agent review tool on PR repo 42 from the session next to the chosen replica.
async fn fixture_agent(
    State(state): State<ProxyState>,
    Json(req): Json<AgentRequest>,
) -> Json<Value> {
    let agent = match req.replica.as_deref() {
        Some("b") => &state.agent_b,
        _ => &state.agent_a,
    };
    let result = if req.tool == "feedback" {
        agent.feedback(42, &req.head_sha, req.args).await
    } else {
        let args = if req.args.is_null() {
            json!({})
        } else {
            req.args
        };
        agent.call(42, &req.head_sha, &req.tool, args).await
    };
    Json(match result {
        Ok(body) => json!({ "ok": true, "body": body }),
        Err(error) => json!({ "ok": false, "error": error }),
    })
}

/// Links the seeded plan from the agent session next to replica A.
async fn fixture_link_plan(State(state): State<ProxyState>) -> Json<Value> {
    Json(match state.agent_a.link_plan(&state.plan_url).await {
        Ok(body) => json!({ "ok": true, "body": body }),
        Err(error) => json!({ "ok": false, "error": error }),
    })
}

#[derive(Deserialize)]
struct PlanFeedbackRequest {
    generation: String,
}

/// `reviews_feedback` on the seeded plan at `generation`, from the same agent session.
async fn fixture_plan_feedback(
    State(state): State<ProxyState>,
    Json(req): Json<PlanFeedbackRequest>,
) -> Json<Value> {
    let args = json!({ "plan_url": state.plan_url, "generation": req.generation });
    Json(match state.agent_a.invoke("feedback", args).await {
        Ok(body) => json!({ "ok": true, "body": body }),
        Err(error) => json!({ "ok": false, "error": error }),
    })
}
