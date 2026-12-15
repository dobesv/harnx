// SPDX-License-Identifier: MIT OR Apache-2.0

//! Per-repository GitHub App installations: lookup, binding cache and per-installation
//! token cache, against a mocked GitHub API.

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering},
        Arc, Mutex,
    },
};

use axum::{
    body::to_bytes,
    extract::{Path, Request, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use harnx_review::{
    github::{Backend, Endpoints, Github, RepoContext},
    model::RepoName,
};
use serde_json::json;
use url::Url;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const ALPHA: u64 = 101;
const BETA: u64 = 202;

struct MockRepo {
    id: u64,
    owner: &'static str,
    name: &'static str,
    installation: AtomicU64,
}

#[derive(Default)]
struct Calls {
    name_lookups: AtomicU64,
    id_lookups: AtomicU64,
    minted: Mutex<HashMap<u64, u64>>,
    /// (path, bearer) for every installation-token request.
    requests: Mutex<Vec<(String, String)>>,
}

struct MockState {
    repos: Vec<MockRepo>,
    calls: Calls,
    unauthorized_once: AtomicBool,
    /// Lifetime of minted installation tokens, in seconds.
    token_seconds: AtomicI64,
    /// An installation whose tokens can't be minted even though lookups still name it.
    deleted: AtomicU64,
}

fn by_name<'a>(repos: &'a [MockRepo], owner: &str, name: &str) -> Option<&'a MockRepo> {
    repos
        .iter()
        .find(|r| r.owner.eq_ignore_ascii_case(owner) && r.name.eq_ignore_ascii_case(name))
}

fn by_id(repos: &[MockRepo], id: u64) -> Option<&MockRepo> {
    repos.iter().find(|r| r.id == id)
}

impl MockState {
    fn minted(&self, installation: u64) -> u64 {
        self.calls
            .minted
            .lock()
            .unwrap()
            .get(&installation)
            .copied()
            .unwrap_or(0)
    }
    fn lookups(&self) -> (u64, u64) {
        (
            self.calls.name_lookups.load(Ordering::SeqCst),
            self.calls.id_lookups.load(Ordering::SeqCst),
        )
    }
    fn bearers_for(&self, path: &str) -> Vec<String> {
        self.calls
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| p == path)
            .map(|(_, b)| b.clone())
            .collect()
    }
}

struct Mock {
    state: Arc<MockState>,
    url: Url,
    key: std::path::PathBuf,
    _root: tempfile::TempDir,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Mock {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Mock {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let key = root.path().join("app-key.pem");
        tokio::fs::write(&key, include_bytes!("data/app-test-key.pem"))
            .await
            .unwrap();
        let state = Arc::new(MockState {
            repos: vec![
                MockRepo {
                    id: ALPHA,
                    owner: "acme",
                    name: "alpha",
                    installation: AtomicU64::new(1),
                },
                MockRepo {
                    id: BETA,
                    owner: "other",
                    name: "beta",
                    installation: AtomicU64::new(2),
                },
            ],
            calls: Calls::default(),
            unauthorized_once: AtomicBool::new(false),
            token_seconds: AtomicI64::new(3600),
            deleted: AtomicU64::new(0),
        });
        let app = Router::new()
            .route("/app/installations/{id}/access_tokens", post(mint))
            .route(
                "/repos/{owner}/{repo}/installation",
                get(installation_by_name),
            )
            .route("/repositories/{id}/installation", get(installation_by_id))
            .route("/repos/{owner}/{repo}", get(metadata))
            .route("/repositories/{id}", get(identity))
            .route("/repos/{owner}/{repo}/commits/{*reference}", get(commit))
            .route("/graphql", post(graphql))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            state,
            url,
            key,
            _root: root,
            server,
        }
    }

    fn github(&self, installation_id: Option<u64>) -> Arc<Github> {
        Github::with_endpoints(
            Backend::App {
                app_id: "123".into(),
                installation_id,
                private_key_file: self.key.clone(),
            },
            Endpoints::loopback_fixture(self.url.clone(), self.url.clone()).unwrap(),
        )
        .unwrap()
    }
}

fn bearer(request: &Request) -> String {
    request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("")
        .to_owned()
}

fn require_jwt(request: &Request) {
    assert_eq!(
        bearer(request).split('.').count(),
        3,
        "App endpoints take the App JWT"
    );
}

/// Installation tokens look like `inst-<installation>-<n>`.
fn token_installation(token: &str) -> Option<u64> {
    token.strip_prefix("inst-")?.split('-').next()?.parse().ok()
}

/// Records the request and returns whether its token belongs to `repo`'s installation.
fn authorized(state: &MockState, request: &Request, repo: Option<&MockRepo>) -> bool {
    let token = bearer(request);
    state
        .calls
        .requests
        .lock()
        .unwrap()
        .push((request.uri().path().to_owned(), token.clone()));
    repo.is_some_and(|r| token_installation(&token) == Some(r.installation.load(Ordering::SeqCst)))
}

async fn mint(
    State(state): State<Arc<MockState>>,
    Path(id): Path<u64>,
    request: Request,
) -> Response {
    require_jwt(&request);
    // An installation no repository belongs to has been deleted (uninstalled).
    if state.deleted.load(Ordering::SeqCst) == id
        || !state
            .repos
            .iter()
            .any(|r| r.installation.load(Ordering::SeqCst) == id)
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let n = {
        let mut minted = state.calls.minted.lock().unwrap();
        let n = minted.entry(id).or_default();
        *n += 1;
        *n
    };
    let expires =
        chrono::Utc::now() + chrono::Duration::seconds(state.token_seconds.load(Ordering::SeqCst));
    (
        StatusCode::CREATED,
        Json(json!({"token": format!("inst-{id}-{n}"), "expires_at": expires.to_rfc3339()})),
    )
        .into_response()
}

fn installation_reply(repo: Option<&MockRepo>) -> Response {
    match repo {
        Some(repo) => Json(json!({"id": repo.installation.load(Ordering::SeqCst)})).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn installation_by_name(
    State(state): State<Arc<MockState>>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Response {
    require_jwt(&request);
    state.calls.name_lookups.fetch_add(1, Ordering::SeqCst);
    installation_reply(by_name(&state.repos, &owner, &name))
}

async fn installation_by_id(
    State(state): State<Arc<MockState>>,
    Path(id): Path<u64>,
    request: Request,
) -> Response {
    require_jwt(&request);
    state.calls.id_lookups.fetch_add(1, Ordering::SeqCst);
    installation_reply(by_id(&state.repos, id))
}

async fn metadata(
    State(state): State<Arc<MockState>>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Response {
    let repo = by_name(&state.repos, &owner, &name);
    if !authorized(&state, &request, repo) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if state.unauthorized_once.swap(false, Ordering::SeqCst) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let repo = repo.unwrap();
    Json(json!({"id": repo.id, "full_name": format!("{}/{}", repo.owner, repo.name), "default_branch": "main"}))
        .into_response()
}

async fn identity(
    State(state): State<Arc<MockState>>,
    Path(id): Path<u64>,
    request: Request,
) -> Response {
    let repo = by_id(&state.repos, id);
    if !authorized(&state, &request, repo) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let repo = repo.unwrap();
    Json(json!({"id": repo.id, "full_name": format!("{}/{}", repo.owner, repo.name)}))
        .into_response()
}

async fn commit(
    State(state): State<Arc<MockState>>,
    Path((owner, name, _reference)): Path<(String, String, String)>,
    request: Request,
) -> Response {
    let repo = by_name(&state.repos, &owner, &name);
    if !authorized(&state, &request, repo) {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(json!({"sha": SHA, "node_id": format!("C_{}", repo.unwrap().id)})).into_response()
}

async fn graphql(State(state): State<Arc<MockState>>, request: Request) -> Response {
    let token = bearer(&request);
    state
        .calls
        .requests
        .lock()
        .unwrap()
        .push(("/graphql".into(), token.clone()));
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(request.into_body(), 8192).await.unwrap()).unwrap();
    let node = body["variables"]["id"]
        .as_str()
        .and_then(|id| id.strip_prefix("C_"))
        .and_then(|id| id.parse::<u64>().ok())
        .and_then(|id| by_id(&state.repos, id))
        .filter(|repo| token_installation(&token) == Some(repo.installation.load(Ordering::SeqCst)))
        .map(|repo| json!({"oid": SHA, "repository": {"fullDatabaseId": repo.id}}));
    Json(json!({"data": {"node": node}})).into_response()
}

fn alpha() -> RepoName {
    RepoName::new("acme", "alpha").unwrap()
}
fn beta() -> RepoName {
    RepoName::new("other", "beta").unwrap()
}

#[tokio::test]
async fn name_first_resolves_by_name_then_id_only_calls_use_the_binding() {
    let mock = Mock::new().await;
    let github = mock.github(None);
    let repo = github.authorize(&alpha(), None).await.unwrap();
    assert_eq!(repo.id, ALPHA);
    assert_eq!(mock.state.lookups(), (1, 0), "documented name lookup only");

    // Id-only flows for that repository are served from the binding.
    let repo = github
        .authorize_id_with_token(ALPHA, None, None)
        .await
        .unwrap();
    assert_eq!(repo.name, alpha());
    github.credential(RepoContext::ById(ALPHA)).await.unwrap();
    assert_eq!(mock.state.lookups(), (1, 0), "no further lookups");
    assert_eq!(mock.state.minted(1), 1);
}

#[tokio::test]
async fn id_only_flow_with_cold_cache_resolves_by_repository_id() {
    let mock = Mock::new().await;
    let github = mock.github(None);
    let repo = github
        .authorize_id_with_token(BETA, Some("main"), None)
        .await
        .unwrap();
    assert_eq!(repo.name, beta());
    assert_eq!(
        mock.state.lookups(),
        (0, 1),
        "id lookup once; the verified name is bound without a name lookup"
    );
    github.authorize(&beta(), None).await.unwrap();
    assert_eq!(mock.state.lookups(), (0, 1));
}

#[tokio::test]
async fn repositories_in_different_installations_use_distinct_tokens_minted_once() {
    let mock = Mock::new().await;
    let github = mock.github(None);
    for _ in 0..3 {
        github.authorize(&alpha(), None).await.unwrap();
        github.authorize(&beta(), None).await.unwrap();
    }
    assert_eq!(mock.state.minted(1), 1, "installation 1 token reused");
    assert_eq!(mock.state.minted(2), 1, "installation 2 token reused");
    assert!(mock
        .state
        .bearers_for("/repos/acme/alpha")
        .iter()
        .all(|t| t == "inst-1-1"));
    assert!(mock
        .state
        .bearers_for("/repos/other/beta")
        .iter()
        .all(|t| t == "inst-2-1"));
    assert_ne!(
        github
            .credential(RepoContext::ById(ALPHA))
            .await
            .unwrap()
            .expose(),
        github
            .credential(RepoContext::ById(BETA))
            .await
            .unwrap()
            .expose()
    );
}

#[tokio::test]
async fn concurrent_refreshes_of_one_installation_mint_once() {
    let mock = Mock::new().await;
    let github = mock.github(None);
    github.authorize(&alpha(), None).await.unwrap();
    github.invalidate_credential(RepoContext::ById(ALPHA)).await;
    let name = alpha();
    let calls = (0..8).map(|_| github.credential(RepoContext::ByName(&name)));
    let tokens = futures_util::future::join_all(calls).await;
    assert!(tokens
        .iter()
        .all(|t| t.as_ref().unwrap().expose() == "inst-1-2"));
    assert_eq!(mock.state.minted(1), 2, "one refresh shared by all callers");
}

#[tokio::test]
async fn unauthorized_evicts_the_installation_token_and_retries_once() {
    let mock = Mock::new().await;
    let github = mock.github(None);
    github.authorize(&alpha(), None).await.unwrap();
    mock.state.unauthorized_once.store(true, Ordering::SeqCst);
    github.authorize(&alpha(), None).await.unwrap();
    assert_eq!(mock.state.minted(1), 2, "one fresh token after 401");
    assert_eq!(mock.state.minted(2), 0, "other installations untouched");
    assert_eq!(mock.state.lookups(), (1, 0), "401 keeps the binding");
}

#[tokio::test]
async fn stale_binding_404_re_resolves_once() {
    let mock = Mock::new().await;
    let github = mock.github(None);
    github.authorize(&alpha(), None).await.unwrap();
    assert_eq!(mock.state.lookups(), (1, 0));

    // Transfer alpha to installation 2: the cached binding now yields a 404.
    mock.state.repos[0].installation.store(2, Ordering::SeqCst);
    let repo = github
        .authorize_id_with_token(ALPHA, None, None)
        .await
        .unwrap();
    assert_eq!(repo.id, ALPHA);
    assert_eq!(mock.state.lookups().1, 1, "re-resolved by id once");
    assert_eq!(mock.state.minted(2), 1);
    let bearers = mock.state.bearers_for(&format!("/repositories/{ALPHA}"));
    assert_eq!(bearers, ["inst-1-1", "inst-2-1"], "one retry");

    // An installation lookup 404 is final (no retry) and is never cached.
    let (names, ids) = mock.state.lookups();
    let missing = RepoName::new("acme", "missing").unwrap();
    let error = github.authorize(&missing, None).await.unwrap_err();
    assert_eq!(error.status, StatusCode::NOT_FOUND);
    assert_eq!(
        mock.state.lookups(),
        (names + 1, ids),
        "misses aren't cached"
    );
    github.authorize(&missing, None).await.unwrap_err();
    assert_eq!(mock.state.lookups(), (names + 2, ids));
}

#[tokio::test]
async fn explicit_installation_id_makes_no_lookups() {
    let mock = Mock::new().await;
    let github = mock.github(Some(1));
    github.authorize(&alpha(), None).await.unwrap();
    github
        .authorize_id_with_token(ALPHA, None, None)
        .await
        .unwrap();
    assert_eq!(mock.state.lookups(), (0, 0));
    assert_eq!(mock.state.minted(1), 1);
    // A repository outside the configured installation fails without a lookup.
    github.authorize(&beta(), None).await.unwrap_err();
    assert_eq!(mock.state.lookups(), (0, 0));
    assert_eq!(mock.state.minted(2), 0);
}

#[tokio::test]
async fn supplied_user_token_never_resolves_an_installation() {
    let mock = Mock::new().await;
    let github = mock.github(None);
    let user = harnx_review::github::Secret::new("inst-1-user".into()).unwrap();
    github
        .authorize_with_token(&alpha(), None, Some(&user))
        .await
        .unwrap();
    assert_eq!(mock.state.lookups(), (0, 0));
    assert_eq!(mock.state.minted(1), 0);
}

#[tokio::test]
async fn name_first_stale_binding_404_re_resolves_by_name_once() {
    let mock = Mock::new().await;
    let github = mock.github(None);
    github.authorize(&alpha(), None).await.unwrap();
    mock.state.repos[0].installation.store(2, Ordering::SeqCst);
    let repo = github.authorize(&alpha(), None).await.unwrap();
    assert_eq!(repo.id, ALPHA);
    assert_eq!(mock.state.lookups(), (2, 0), "re-resolved by name once");
    assert_eq!(
        mock.state.bearers_for("/repos/acme/alpha"),
        ["inst-1-1", "inst-1-1", "inst-2-1"],
        "first read, stale 404, one retry"
    );
    // The new binding serves id-only calls without another lookup.
    github
        .authorize_id_with_token(ALPHA, None, None)
        .await
        .unwrap();
    assert_eq!(mock.state.lookups(), (2, 0));
}

#[tokio::test]
async fn deleted_installation_forgets_the_binding_and_re_resolves_once() {
    let mock = Mock::new().await;
    // Short-lived tokens are re-minted on every use.
    mock.state.token_seconds.store(120, Ordering::SeqCst);
    let github = mock.github(None);
    github.authorize(&alpha(), None).await.unwrap();
    assert_eq!(mock.state.lookups(), (1, 0));

    // Uninstall and reinstall: installation 1 is gone, alpha now belongs to 3.
    mock.state.repos[0].installation.store(3, Ordering::SeqCst);
    let repo = github.authorize(&alpha(), None).await.unwrap();
    assert_eq!(repo.id, ALPHA);
    assert_eq!(
        mock.state.lookups(),
        (2, 0),
        "one fresh lookup after the mint 404"
    );
    assert!(mock.state.minted(3) >= 1);
    github
        .authorize_id_with_token(ALPHA, None, None)
        .await
        .unwrap();
    assert_eq!(mock.state.lookups(), (2, 0), "rebound to installation 3");
}

#[tokio::test]
async fn deleted_installation_from_a_fresh_lookup_is_not_retried() {
    let mock = Mock::new().await;
    let github = mock.github(None);
    // The lookup names installation 1 but its token can't be minted.
    mock.state.deleted.store(1, Ordering::SeqCst);
    let error = github.authorize(&alpha(), None).await.unwrap_err();
    assert_eq!(error.status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        mock.state.lookups(),
        (1, 0),
        "no retry after a fresh lookup"
    );
    github.authorize(&alpha(), None).await.unwrap_err();
    assert_eq!(mock.state.lookups(), (2, 0), "nothing was cached");
}

#[tokio::test]
async fn tokens_refresh_five_minutes_before_expiry() {
    let mock = Mock::new().await;
    let github = mock.github(Some(1));
    // Valid for 400 s: outside the 300 s refresh window, so it's reused.
    mock.state.token_seconds.store(400, Ordering::SeqCst);
    github.credential(RepoContext::ById(ALPHA)).await.unwrap();
    github.credential(RepoContext::ById(ALPHA)).await.unwrap();
    assert_eq!(mock.state.minted(1), 1);

    // Valid for 240 s: inside the window, so every use mints a fresh token.
    mock.state.token_seconds.store(240, Ordering::SeqCst);
    github.invalidate_credential(RepoContext::ById(ALPHA)).await;
    let first = github.credential(RepoContext::ById(ALPHA)).await.unwrap();
    let second = github.credential(RepoContext::ById(ALPHA)).await.unwrap();
    assert_ne!(first.expose(), second.expose());
    assert_eq!(mock.state.minted(1), 3);
}
