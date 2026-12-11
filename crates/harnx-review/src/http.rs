// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::policy;
use std::{
    sync::{atomic::Ordering, Arc},
    time::Duration,
};

use async_trait::async_trait;
use axum::{
    extract::{DefaultBodyLimit, Query, State},
    http::{header, HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use crate::{
    error::{Error, Result},
    model::{CompareRequest, FileEntry, FileRequest, RepoName, ReviewTarget, Snapshot, Source},
    Service,
};

mod assets;
use assets::{asset, compare_page, index, runtime_config};

/// T2 supplies browser OAuth authorization here. Machine credentials must not authorize these raw-content routes.
/// Returns canonical immutable repository id only after the user's Contents-read probe succeeds.
#[async_trait]
pub trait AccessControl: Send + Sync {
    async fn browser_repository(
        &self,
        headers: &HeaderMap,
        repo: &RepoName,
        requested_ref: Option<&str>,
    ) -> Result<u64>;
}

pub struct DenyAccess;
#[async_trait]
impl AccessControl for DenyAccess {
    async fn browser_repository(
        &self,
        _: &HeaderMap,
        _: &RepoName,
        _: Option<&str>,
    ) -> Result<u64> {
        Err(Error::new(
            StatusCode::UNAUTHORIZED,
            "authentication_required",
            "GitHub browser authentication required",
        ))
    }
}

#[derive(Clone)]
pub struct AppState {
    pub service: Arc<Service>,
    pub access: Arc<dyn AccessControl>,
    requests: Arc<Semaphore>,
}
impl AppState {
    pub fn new(service: Arc<Service>, access: Arc<dyn AccessControl>) -> Self {
        Self {
            service,
            access,
            requests: Arc::new(Semaphore::new(policy::HTTP_REQUESTS)),
        }
    }
}

/// All paths are relative to public_base. Keep proxy prefix intact; no root-absolute asset URLs.
pub fn router(state: AppState) -> Router {
    let prefix = state.service.cache.config().prefix().to_owned();
    let inner = Router::new()
        .route("/healthz", get(|| async { "ok\n" }))
        .route("/metrics", get(metrics))
        .route("/api/config", get(runtime_config))
        .route("/api/compare", get(compare_get).post(compare_post))
        .route("/api/snapshot", post(snapshot_post))
        .route("/api/file", get(file_get).post(file_post))
        .route("/{owner}/{repo}/compare/{*spec}", get(compare_page))
        .route("/", get(index))
        .fallback(get(asset));
    let mounted = if prefix.is_empty() {
        inner
    } else {
        Router::new()
            .nest(&prefix, inner)
            .route(&format!("{prefix}/"), get(index))
    };
    mounted
        .layer(DefaultBodyLimit::max(policy::HTTP_BODY_BYTES))
        .layer(middleware::from_fn_with_state(state.clone(), bounds))
        .with_state(state)
}

async fn bounds(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    let Ok(_permit) = state.requests.clone().try_acquire_owned() else {
        return Error::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "busy",
            "request concurrency limit exceeded",
        )
        .into_response();
    };
    if request.uri().to_string().len() > policy::HTTP_URL_BYTES {
        return Error::limit("request URL exceeds 64 KiB").into_response();
    }
    let mut response = match tokio::time::timeout(
        Duration::from_secs(policy::HTTP_DEADLINE_SECONDS),
        next.run(request),
    )
    .await
    {
        Ok(response) => response,
        Err(_) => Error::new(
            StatusCode::GATEWAY_TIMEOUT,
            "request_timeout",
            "request deadline exceeded",
        )
        .into_response(),
    };
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        header::HeaderValue::from_static("same-origin"),
    );
    response
}

#[derive(Deserialize)]
struct CompareQuery {
    owner: String,
    repo: String,
    repo_id: Option<u64>,
    base: Option<String>,
    merge_base_sha: Option<String>,
    head: String,
    #[serde(default)]
    source: Source,
    base_label: Option<String>,
    head_label: Option<String>,
}
async fn compare_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<CompareQuery>,
) -> Result<Response> {
    compare(
        state,
        headers,
        CompareRequest {
            repo: RepoName::new(&query.owner, &query.repo)?,
            repo_id: query.repo_id,
            base: query.base,
            merge_base_sha: query.merge_base_sha,
            head: query.head,
            source: query.source,
            base_label: query.base_label,
            head_label: query.head_label,
        },
    )
    .await
}
async fn compare_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CompareRequest>,
) -> Result<Response> {
    compare(state, headers, request).await
}
async fn compare(state: AppState, headers: HeaderMap, request: CompareRequest) -> Result<Response> {
    request.validate()?;
    let id = state
        .access
        .browser_repository(&headers, &request.repo, Some(&request.head))
        .await?;
    bounded_json(&state.service.compare(request, id).await?)
}
async fn snapshot_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(snapshot): Json<Snapshot>,
) -> Result<Response> {
    snapshot.validate_locator()?;
    let id = state
        .access
        .browser_repository(&headers, &snapshot.repo.name, Some(&snapshot.head_sha))
        .await?;
    let (_handle, files) = state.service.verified_snapshot(&snapshot, id).await?;
    #[derive(Serialize)]
    struct Verified {
        snapshot: Snapshot,
        target: ReviewTarget,
        files: Vec<FileEntry>,
    }
    bounded_json(&Verified {
        target: snapshot.review_target(),
        snapshot,
        files,
    })
}
#[derive(Deserialize)]
struct FileQuery {
    locator: String,
}
async fn file_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<FileQuery>,
) -> Result<Response> {
    let request = serde_json::from_str(&query.locator)
        .map_err(|_| Error::invalid("invalid file locator JSON"))?;
    file(state, headers, request).await
}
async fn file_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<FileRequest>,
) -> Result<Response> {
    file(state, headers, request).await
}
async fn file(state: AppState, headers: HeaderMap, request: FileRequest) -> Result<Response> {
    request.snapshot.validate_locator()?;
    let id = state
        .access
        .browser_repository(
            &headers,
            &request.snapshot.repo.name,
            Some(&request.snapshot.head_sha),
        )
        .await?;
    bounded_json(&state.service.file(request, id).await?)
}

pub fn bounded_json(value: &impl Serialize) -> Result<Response> {
    let bytes = serde_json::to_vec(value).map_err(|_| Error::internal())?;
    if bytes.len() > policy::HTTP_RESPONSE_BYTES {
        return Err(Error::limit(
            "response exceeds 8 MiB; select fewer/smaller files",
        ));
    }
    Ok(([(header::CONTENT_TYPE, "application/json")], bytes).into_response())
}

async fn metrics(State(state): State<AppState>) -> String {
    let metrics = &state.service.git.metrics;
    format!("# TYPE harnx_review_git_commands_total counter\nharnx_review_git_commands_total {}\n# TYPE harnx_review_git_fetches_total counter\nharnx_review_git_fetches_total {}\n# TYPE harnx_review_git_failures_total counter\nharnx_review_git_failures_total {}\n",
        metrics.commands.load(Ordering::Relaxed), metrics.fetches.load(Ordering::Relaxed), metrics.failures.load(Ordering::Relaxed))
}
