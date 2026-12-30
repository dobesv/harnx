// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::fixtures::{Fixture, TOKEN};
use axum::{
    body::{to_bytes, Body},
    extract::{Request, State},
    http::{header, HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::Utc;
use harnx_credentials::Keyring;
use harnx_review::{
    access::AccessMode,
    auth::{
        config::{AuthConfig, AuthPolicy, OAuthEndpoints, OAuthProvider},
        Auth, AuthOptions, BrowserGrant,
    },
    error::Result as ReviewResult,
    github::{Backend, Endpoints, Github},
    http::{self, AppState},
    listener::Bounds,
    model::RepoName,
    Service,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
};
use tower::ServiceExt;
use url::Url;

pub mod failure;
pub mod recording;

/// Header-driven repository checks: verify the browser from `headers`, then authorize the repo.
#[async_trait::async_trait]
pub trait AuthExt {
    async fn browser_repository_actor(
        &self,
        headers: &HeaderMap,
        repo: &RepoName,
        reference: Option<&str>,
    ) -> ReviewResult<BrowserGrant>;
    async fn browser_mutation_actor(
        &self,
        headers: &HeaderMap,
        repo: &RepoName,
        reference: Option<&str>,
    ) -> ReviewResult<BrowserGrant>;
    async fn browser_repository_id(
        &self,
        headers: &HeaderMap,
        repo_id: u64,
        reference: Option<&str>,
    ) -> ReviewResult<BrowserGrant>;
    async fn browser_mutation_id(
        &self,
        headers: &HeaderMap,
        repo_id: u64,
        reference: Option<&str>,
    ) -> ReviewResult<BrowserGrant>;
    async fn browser_repository(
        &self,
        headers: &HeaderMap,
        repo: &RepoName,
        reference: Option<&str>,
    ) -> ReviewResult<u64> {
        Ok(self
            .browser_repository_actor(headers, repo, reference)
            .await?
            .repository
            .id)
    }
}
#[async_trait::async_trait]
impl AuthExt for Auth {
    async fn browser_repository_actor(
        &self,
        headers: &HeaderMap,
        repo: &RepoName,
        reference: Option<&str>,
    ) -> ReviewResult<BrowserGrant> {
        let browser = self.verify(headers, false).await?;
        self.repository(&browser, repo, reference).await
    }
    async fn browser_mutation_actor(
        &self,
        headers: &HeaderMap,
        repo: &RepoName,
        reference: Option<&str>,
    ) -> ReviewResult<BrowserGrant> {
        let browser = self.verify(headers, true).await?;
        self.repository(&browser, repo, reference).await
    }
    async fn browser_repository_id(
        &self,
        headers: &HeaderMap,
        repo_id: u64,
        reference: Option<&str>,
    ) -> ReviewResult<BrowserGrant> {
        let browser = self.verify(headers, false).await?;
        self.repository_id(&browser, repo_id, reference).await
    }
    async fn browser_mutation_id(
        &self,
        headers: &HeaderMap,
        repo_id: u64,
        reference: Option<&str>,
    ) -> ReviewResult<BrowserGrant> {
        let browser = self.verify(headers, true).await?;
        self.repository_id(&browser, repo_id, reference).await
    }
}

/// The production OAuth stack around `app`: browser authentication inside the outer bounds.
pub fn protect(auth: Arc<Auth>, prefix: &str, app: Router) -> Router {
    Bounds::default().wrap(AccessMode::OAuth(auth).protect(prefix, app))
}

pub const CLIENT_SECRET: &str = "test-oauth-client-secret-marker";
pub const REFRESH_TOKEN: &str = "rotating-refresh-secret-marker";
pub const ACCESS_TOKEN: &str = "user-access-secret-marker";
/// The GitHub user who owns the service PAT (`fixtures::TOKEN`).
pub const SERVICE_USER_ID: u64 = 99;

#[derive(Default)]
pub struct OAuthState {
    pub failure: failure::Failures,
    pub codes: Mutex<HashMap<String, (String, u64)>>,
    pub requests: Mutex<Vec<(String, String)>>,
    /// Every request the mock received, in arrival order.
    pub log: Mutex<Vec<recording::GithubRequest>>,
    pub exchange_calls: AtomicU64,
    pub exchange_error: AtomicBool,
    pub exchange_redirect: AtomicBool,
    pub reused_name: AtomicBool,
    pub refresh_calls: AtomicU64,
    pub installation_calls: AtomicU64,
    pub short_access: AtomicBool,
    pub non_expiring: AtomicBool,
    pub user_denied: AtomicBool,
    pub service_denied: AtomicBool,
    pub user_revoked: AtomicBool,
    /// Every user has another login than before. Their ids stay the same.
    pub renamed: AtomicBool,
    pub outage: AtomicBool,
    pub refresh_error: AtomicBool,
    pub refresh_redirect: AtomicBool,
    pub refresh_wrong_user: AtomicBool,
    pub hold_refresh: AtomicBool,
    pub entered: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
    pub missing_ref: AtomicBool,
    pub empty: AtomicBool,
    pub repo_id: AtomicU64,
    pub mismatch_id: AtomicBool,
    pub canonical: Mutex<String>,
    pub remote: std::path::PathBuf,
    pub user_contents_id: AtomicU64,
    pub service_contents_id: AtomicU64,
    /// GET /user with the service token never answers (local-mode identity probe).
    pub hold_user: AtomicBool,
    /// GET compare never answers (`reviews_link`'s merge-base lookup).
    pub hold_compare: AtomicBool,
}
pub struct AuthFixture {
    pub git: Fixture,
    pub state: Arc<OAuthState>,
    pub js: async_nats::jetstream::Context,
    pub origin: Url,
    pub base: Url,
    pub provider: OAuthProvider,
    _broker: harnx_test_bins::NatsServerHandle,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for AuthFixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl AuthFixture {
    pub async fn new(provider: OAuthProvider) -> Self {
        Self::with_nats_config(provider, "", async_nats::ConnectOptions::new()).await
    }
    /// [`Self::new`] on a broker started with `nats_config` (nats-server config file syntax),
    /// with [`Self::js`] connected through `connect`.
    pub async fn with_nats_config(
        provider: OAuthProvider,
        nats_config: &str,
        connect: async_nats::ConnectOptions,
    ) -> Self {
        let git = Fixture::new().await;
        let broker = harnx_test_bins::spawn_configured_nats_server(nats_config)
            .await
            .unwrap()
            .expect("pinned nats-server required");
        let js = async_nats::jetstream::new(connect.connect(broker.url()).await.unwrap());
        let state = Arc::new(OAuthState {
            remote: git.remote.clone(),
            ..Default::default()
        });
        state.repo_id.store(42, Ordering::SeqCst);
        *state.canonical.lock().unwrap() = "owner/repo".into();
        let (origin, server) = serve_mock(state.clone()).await;
        let key = Keyring::generate_key_file().unwrap();
        tokio::fs::write(git.root.path().join("keyring"), key.expose())
            .await
            .unwrap();
        tokio::fs::write(git.root.path().join("oauth-secret"), CLIENT_SECRET)
            .await
            .unwrap();
        Self {
            git,
            state,
            js,
            origin,
            base: Url::parse("https://review.example.test/review/").unwrap(),
            provider,
            _broker: broker,
            server,
        }
    }
    /// The fixture broker's URL. It accepts anonymous clients.
    pub fn nats_url(&self) -> String {
        self._broker.url().to_owned()
    }
    /// Writes [`Self::config`] as an `--auth-config` file under the fixture root.
    #[cfg(unix)]
    pub async fn write_auth_config(&self) -> std::path::PathBuf {
        let config = self.config();
        let path = self.git.root.path().join("auth.json");
        tokio::fs::write(
            &path,
            json!({
                "keyring_file": config.keyring_file, "provider": "oauth-app",
                "client_id": config.client_id, "client_secret_file": config.client_secret_file
            })
            .to_string(),
        )
        .await
        .unwrap();
        path
    }
    pub fn config(&self) -> AuthConfig {
        AuthConfig {
            keyring_file: self.git.root.path().join("keyring"),
            client_secret_file: self.git.root.path().join("oauth-secret"),
            provider: self.provider,
            client_id: "test-client-id".into(),
        }
    }
    pub async fn github(&self) -> Arc<Github> {
        let backend = if self.provider == OAuthProvider::GithubApp {
            let path = self.git.root.path().join("auth-app-key");
            tokio::fs::write(&path, include_bytes!("../data/app-test-key.pem"))
                .await
                .unwrap();
            Backend::App {
                app_id: "app-id".into(),
                installation_id: Some(456),
                private_key_file: path,
            }
        } else {
            Backend::PatFile(self.git.root.path().join("token"))
        };
        Github::with_endpoints(
            backend,
            Endpoints::loopback_fixture(self.origin.clone(), self.git.url.clone()).unwrap(),
        )
        .unwrap()
    }
    pub async fn auth(&self) -> Arc<Auth> {
        self.auth_policy(AuthPolicy::default()).await
    }
    pub async fn auth_policy(&self, policy: AuthPolicy) -> Arc<Auth> {
        Auth::open(
            self.config(),
            &self.js,
            self.github().await,
            self.base.clone(),
            AuthOptions {
                policy,
                endpoints: OAuthEndpoints::loopback_fixture(self.origin.clone()).unwrap(),
                ..Default::default()
            },
        )
        .await
        .unwrap()
    }
    pub async fn app(&self, replica: &str, auth: Arc<Auth>) -> Router {
        let mut config = self.git.config(replica);
        config.public_base = self.base.clone();
        let prefix = config.prefix().to_owned();
        let service = Service::new(config, self.github().await).await.unwrap();
        let access = AccessMode::OAuth(auth.clone());
        protect(
            auth,
            &prefix,
            http::router(AppState::new(service, Arc::new(access))),
        )
    }
    pub async fn signed_in_app(&self, replica: &str, auth: Arc<Auth>) -> (Router, String, String) {
        let app = self.app(replica, auth).await;
        let cookie = self.login(&app, 7).await;
        let csrf = Self::csrf(&app, &cookie).await;
        (app, cookie, csrf)
    }
    pub async fn start(&self, app: &Router, user: u64) -> Started {
        let response = call(app, Method::GET, "/review/auth/login?return_to=%2Freview%2Fowner%2Frepo%2Fcompare%2Fmain...feature%2Fname", &HeaderMap::new(), None).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let cookie = cookie(&response, true);
        let location = Url::parse(response.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        let params: HashMap<_, _> = location.query_pairs().into_owned().collect();
        assert_eq!(
            params["redirect_uri"],
            self.base.join("auth/callback").unwrap().as_str()
        );
        assert_eq!(params["code_challenge_method"], "S256");
        assert_eq!(
            params.get("scope").map(String::as_str),
            if self.provider == OAuthProvider::OAuthApp {
                Some("repo")
            } else {
                None
            }
        );
        let state = params["state"].clone();
        self.state
            .codes
            .lock()
            .unwrap()
            .insert(state.clone(), (params["code_challenge"].clone(), user));
        Started { state, cookie }
    }
    pub async fn finish(app: &Router, started: &Started) -> Response {
        call(
            app,
            Method::GET,
            &format!(
                "/review/auth/callback?state={}&code={}",
                started.state, started.state
            ),
            &headers(&started.cookie),
            None,
        )
        .await
    }
    pub async fn login(&self, app: &Router, user: u64) -> String {
        let start = self.start(app, user).await;
        let response = Self::finish(app, &start).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            response.headers()[header::LOCATION],
            "https://review.example.test/review/owner/repo/compare/main...feature/name"
        );
        cookie(&response, false)
    }
    pub async fn csrf(app: &Router, cookie: &str) -> String {
        let response = call(
            app,
            Method::GET,
            "/review/api/auth/session",
            &headers(cookie),
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body(response).await;
        assert_eq!(body["actor"]["github_user_id"], 7);
        body["csrf_token"].as_str().unwrap().to_owned()
    }
}
pub struct Started {
    pub state: String,
    pub cookie: String,
}
pub fn hash(value: &str) -> String {
    Sha256::digest(value.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
pub fn headers(cookie: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(header::COOKIE, cookie.parse().unwrap());
    h
}
pub fn mutation_headers(cookie: &str, csrf: &str) -> HeaderMap {
    let mut h = headers(cookie);
    h.insert(
        header::ORIGIN,
        "https://review.example.test".parse().unwrap(),
    );
    h.insert("x-csrf-token", csrf.parse().unwrap());
    h
}
pub fn cookie(response: &Response, flow: bool) -> String {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap())
        .find(|v| v.contains("_flow=") == flow)
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}
pub async fn call(
    app: &Router,
    method: Method,
    path: &str,
    headers: &HeaderMap,
    value: Option<Value>,
) -> Response {
    let mut request = Request::builder().method(method).uri(path);
    *request.headers_mut().unwrap() = headers.clone();
    let bytes = match value {
        Some(value) => {
            request = request.header(header::CONTENT_TYPE, "application/json");
            serde_json::to_vec(&value).unwrap()
        }
        None => Vec::new(),
    };
    app.clone()
        .oneshot(request.body(Body::from(bytes)).unwrap())
        .await
        .unwrap()
}
pub async fn body(response: Response) -> Value {
    serde_json::from_slice(
        &to_bytes(response.into_body(), 10 * 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap()
}
pub fn auth_header(request: &Request) -> &str {
    request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .unwrap_or("")
}

async fn serve_mock(state: Arc<OAuthState>) -> (Url, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route("/login/oauth/access_token", post(token))
        .route("/user", get(user))
        .route("/repositories/{id}", get(metadata_id))
        .route("/repos/{owner}/{repo}", get(metadata))
        .route("/graphql", post(graphql))
        .route("/repos/{owner}/{repo}/commits/{*reference}", get(commit))
        .route("/repos/{owner}/{repo}/compare/{range}", get(compare))
        .route(
            "/repos/{owner}/{repo}/pulls",
            get(|| async { Json(json!([])) }),
        )
        .route("/app/installations/{id}/access_tokens", post(installation))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            failure::inject,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            recording::record,
        ))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    (
        origin,
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        }),
    )
}
async fn token(State(state): State<Arc<OAuthState>>, request: Request) -> Response {
    let bytes = to_bytes(request.into_body(), 32768).await.unwrap();
    let fields: HashMap<_, _> = url::form_urlencoded::parse(&bytes).into_owned().collect();
    assert_eq!(fields["client_id"], "test-client-id");
    assert_eq!(fields["client_secret"], CLIENT_SECRET);
    let refreshing = fields.contains_key("refresh_token");
    let result = if refreshing {
        refresh_user(&state, &fields).await
    } else {
        exchange_user(&state, &fields)
    };
    let user_id = match result {
        Ok(user) => user,
        Err(response) => return response,
    };
    if state.non_expiring.load(Ordering::SeqCst) {
        return Json(json!({"access_token": format!("{ACCESS_TOKEN}-{user_id}-0"), "token_type": "bearer", "scope":"repo"})).into_response();
    }
    let refresh_count = state.refresh_calls.load(Ordering::SeqCst);
    let expires = if state.short_access.load(Ordering::SeqCst) && refresh_count == 0 {
        1
    } else {
        3600
    };
    Json(json!({"access_token":format!("{ACCESS_TOKEN}-{user_id}-{refresh_count}"),"token_type":"bearer","expires_in":expires,"refresh_token": if !refreshing { REFRESH_TOKEN.to_owned() } else { format!("rotated-refresh-secret-{refresh_count}") }, "refresh_token_expires_in":86400})).into_response()
}
async fn user(State(state): State<Arc<OAuthState>>, request: Request) -> Response {
    let token = auth_header(&request);
    if state.user_revoked.load(Ordering::SeqCst) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if token == TOKEN {
        if state.hold_user.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        return Json(json!({"id":SERVICE_USER_ID,"login":"service-owner"})).into_response();
    }
    let id = token
        .strip_prefix(&format!("{ACCESS_TOKEN}-"))
        .and_then(|s| s.split('-').next())
        .unwrap()
        .parse::<u64>()
        .unwrap();
    let login = if state.renamed.load(Ordering::SeqCst) {
        format!("renamed-{id}")
    } else {
        format!("user-{id}")
    };
    Json(json!({"id":id,"login":login})).into_response()
}
async fn metadata(State(state): State<Arc<OAuthState>>, request: Request) -> Response {
    if state.outage.load(Ordering::SeqCst) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let token = auth_header(&request);
    if state.user_revoked.load(Ordering::SeqCst) && token != TOKEN {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut id = state.repo_id.load(Ordering::SeqCst);
    if state.mismatch_id.load(Ordering::SeqCst) && token != TOKEN {
        id += 1;
    }
    let reused =
        state.reused_name.load(Ordering::SeqCst) && request.uri().path() == "/repos/owner/repo";
    let canonical = if reused {
        "owner/repo".into()
    } else {
        state.canonical.lock().unwrap().clone()
    };
    if reused {
        id = 43;
    }
    Json(json!({"id":id,"full_name":canonical,"default_branch":"main"})).into_response()
}
async fn commit(State(state): State<Arc<OAuthState>>, request: Request) -> Response {
    let token = auth_header(&request);
    state
        .requests
        .lock()
        .unwrap()
        .push((request.uri().to_string(), token.into()));
    if (state.user_denied.load(Ordering::SeqCst) && token != TOKEN)
        || (state.service_denied.load(Ordering::SeqCst) && token == TOKEN)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if state.empty.load(Ordering::SeqCst) {
        return StatusCode::CONFLICT.into_response();
    }
    let reference = percent_encoding::percent_decode_str(
        request.uri().path().split("/commits/").nth(1).unwrap(),
    )
    .decode_utf8()
    .unwrap();
    if state.missing_ref.load(Ordering::SeqCst)
        && reference != "main"
        && reference != "refs/heads/main"
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"message":format!("No commit found for SHA: {reference}")})),
        )
            .into_response();
    }
    let id = contents_id(&state, token, request.uri().path());
    crate::github_objects::get_commit(&state.remote, id, &reference).await
}

async fn compare(State(state): State<Arc<OAuthState>>, request: Request) -> Response {
    state
        .requests
        .lock()
        .unwrap()
        .push((request.uri().to_string(), auth_header(&request).into()));
    if state.hold_compare.load(Ordering::SeqCst) {
        std::future::pending::<()>().await;
    }
    let range = request.uri().path().split("/compare/").nth(1).unwrap();
    crate::fixtures::github_compare(&state.remote, state.repo_id.load(Ordering::SeqCst), range)
        .await
}

fn contents_id(state: &OAuthState, token: &str, path: &str) -> u64 {
    let override_id = if token == TOKEN {
        state.service_contents_id.load(Ordering::SeqCst)
    } else {
        state.user_contents_id.load(Ordering::SeqCst)
    };
    if override_id != 0 {
        override_id
    } else if state.reused_name.load(Ordering::SeqCst) && path.starts_with("/repos/owner/repo/") {
        43
    } else {
        state.repo_id.load(Ordering::SeqCst)
    }
}
async fn graphql(State(state): State<Arc<OAuthState>>, request: Request) -> Response {
    state
        .requests
        .lock()
        .unwrap()
        .push((request.uri().to_string(), auth_header(&request).into()));
    let bytes = to_bytes(request.into_body(), 8192).await.unwrap();
    let body = serde_json::from_slice(&bytes).unwrap();
    crate::github_objects::graphql(&state.remote, state.repo_id.load(Ordering::SeqCst), &body)
        .await
        .into_response()
}
async fn installation(State(state): State<Arc<OAuthState>>, request: Request) -> Response {
    assert_eq!(auth_header(&request).split('.').count(), 3);
    state.installation_calls.fetch_add(1, Ordering::SeqCst);
    (StatusCode::CREATED, Json(json!({"token":TOKEN,"expires_at":(Utc::now()+chrono::Duration::hours(1)).to_rfc3339()}))).into_response()
}

async fn metadata_id(State(state): State<Arc<OAuthState>>, request: Request) -> Response {
    let id: u64 = request
        .uri()
        .path()
        .rsplit('/')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    if id != state.repo_id.load(Ordering::SeqCst) {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(json!({"id":id,"full_name":state.canonical.lock().unwrap().clone()})).into_response()
}

async fn refresh_user(
    state: &OAuthState,
    fields: &HashMap<String, String>,
) -> Result<u64, Response> {
    state.refresh_calls.fetch_add(1, Ordering::SeqCst);
    assert_eq!(fields["refresh_token"], REFRESH_TOKEN);
    if state.hold_refresh.load(Ordering::SeqCst) {
        let wait = state.release.notified();
        state.entered.notify_one();
        wait.await;
    }
    if state.refresh_error.load(Ordering::SeqCst) {
        return Err(Json(
            json!({"error":"bad_refresh_token", "error_description":"secret-provider-body-marker"}),
        )
        .into_response());
    }
    if state.refresh_redirect.load(Ordering::SeqCst) {
        return Err((
            StatusCode::FOUND,
            [(header::LOCATION, "https://github.com/login")],
        )
            .into_response());
    }
    Ok(if state.refresh_wrong_user.load(Ordering::SeqCst) {
        8
    } else {
        7
    })
}
fn exchange_user(state: &OAuthState, fields: &HashMap<String, String>) -> Result<u64, Response> {
    state.exchange_calls.fetch_add(1, Ordering::SeqCst);
    if state.exchange_error.load(Ordering::SeqCst) {
        return Err(Json(
            json!({"error":"bad_verification_code", "error_description": "provider-secret-marker"}),
        )
        .into_response());
    }
    if state.exchange_redirect.load(Ordering::SeqCst) {
        return Err((
            StatusCode::FOUND,
            [(header::LOCATION, "https://github.com/login")],
        )
            .into_response());
    }

    assert!(fields["redirect_uri"].ends_with("/review/auth/callback"));
    let (challenge, user) = state
        .codes
        .lock()
        .unwrap()
        .remove(&fields["code"])
        .expect("single-use OAuth code");
    assert_eq!(
        URL_SAFE_NO_PAD.encode(Sha256::digest(fields["code_verifier"].as_bytes())),
        challenge
    );
    Ok(user)
}
