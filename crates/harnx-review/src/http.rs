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
    auth::{AuthorizedRepository, RepoAccess},
    error::{Error, Result},
    model::{FileRequest, RepoName},
    Service,
};

mod assets;
mod comparison;
use assets::{asset, compare_page, index, runtime_config};
use comparison::{compare_get, compare_post, snapshot_post};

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

    /// Same authorization as `browser_repository`, but also hands the service the gate's
    /// backend-side proof when the implementation has one. The default carries only the id,
    /// so the service authorizes the backend side itself as before; no path skips it.
    async fn browser_access(
        &self,
        headers: &HeaderMap,
        repo: &RepoName,
        requested_ref: Option<&str>,
    ) -> Result<BrowserAccess> {
        Ok(BrowserAccess::Checked(
            self.browser_repository(headers, repo, requested_ref)
                .await?,
        ))
    }
}

/// Result of a browser gate: the request-scoped backend proof, or only an authorized id.
pub enum BrowserAccess {
    Proven(AuthorizedRepository),
    Checked(u64),
}
impl BrowserAccess {
    pub fn access(&self) -> RepoAccess<'_> {
        match self {
            Self::Proven(proof) => RepoAccess::Proven(proof),
            Self::Checked(id) => RepoAccess::Checked(*id),
        }
    }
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
    pub reviews: Option<Arc<crate::reviews::ReviewStore>>,
    /// Local mode: no browser login (the web app hides sign-in).
    pub local: bool,
    requests: Arc<Semaphore>,
}
impl AppState {
    pub fn local(mut self) -> Self {
        self.local = true;
        self
    }
    pub fn with_reviews(mut self, reviews: Arc<crate::reviews::ReviewStore>) -> Self {
        self.reviews = Some(reviews);
        self
    }
    pub fn new(service: Arc<Service>, access: Arc<dyn AccessControl>) -> Self {
        Self {
            service,
            access,
            reviews: None,
            local: false,
            requests: Arc::new(Semaphore::new(policy::HTTP_REQUESTS)),
        }
    }
}

/// All paths are relative to public_base. Keep proxy prefix intact; no root-absolute asset URLs.
pub fn router(state: AppState) -> Router {
    let prefix = state.service.cache.config().prefix().to_owned();
    let mut inner = Router::new()
        .route("/healthz", get(|| async { "ok\n" }))
        .route("/metrics", get(metrics))
        .route("/api/config", get(runtime_config))
        .route("/api/compare", get(compare_get).post(compare_post))
        .route("/api/snapshot", post(snapshot_post))
        .route("/api/file", get(file_get).post(file_post))
        .route("/{owner}/{repo}/compare/{*spec}", get(compare_page))
        .route("/", get(index))
        .fallback(get(asset));
    if state.local {
        // Plan review is local mode only; hosted mode has no plan routes at all.
        inner = inner.route("/plans/{plan}", get(assets::plan_page));
    }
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
    let access = state
        .access
        .browser_access(
            &headers,
            &request.snapshot.repo.name,
            Some(&request.snapshot.head_sha),
        )
        .await?;
    bounded_json(&state.service.file_with(request, access.access()).await?)
}

pub fn bounded_json(value: &impl Serialize) -> Result<Response> {
    bounded_json_or(value, "response exceeds 8 MiB; select fewer/smaller files")
}

/// [`bounded_json`] with the limit error's message. Serialization stops as soon as the
/// output passes the limit, so an oversized value is never fully buffered.
pub fn bounded_json_or(value: &impl Serialize, too_large: &'static str) -> Result<Response> {
    json_within(value, policy::HTTP_RESPONSE_BYTES, too_large)
}

fn json_within(value: &impl Serialize, limit: usize, too_large: &'static str) -> Result<Response> {
    let mut bytes = BoundedBuffer {
        bytes: Vec::new(),
        limit,
    };
    match serde_json::to_writer(&mut bytes, value) {
        Ok(()) => Ok(([(header::CONTENT_TYPE, "application/json")], bytes.bytes).into_response()),
        Err(error) if error.is_io() => Err(Error::limit(too_large)),
        Err(_) => Err(Error::internal()),
    }
}

/// A buffer that refuses writes past `limit` bytes.
struct BoundedBuffer {
    bytes: Vec<u8>,
    limit: usize,
}

impl std::io::Write for BoundedBuffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.bytes.len() + buf.len() > self.limit {
            return Err(std::io::Error::other("response limit"));
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn metrics(State(state): State<AppState>) -> String {
    let metrics = &state.service.git.metrics;
    format!("# TYPE harnx_review_git_commands_total counter\nharnx_review_git_commands_total {}\n# TYPE harnx_review_git_fetches_total counter\nharnx_review_git_fetches_total {}\n# TYPE harnx_review_git_failures_total counter\nharnx_review_git_failures_total {}\n",
        metrics.commands.load(Ordering::Relaxed), metrics.fetches.load(Ordering::Relaxed), metrics.failures.load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_json_stops_at_the_limit() {
        // `"abcd"` serializes to 6 bytes.
        let fits = json_within(&"abcd", 6, "too big").unwrap();
        assert_eq!(fits.status(), StatusCode::OK);
        assert_eq!(fits.headers()[header::CONTENT_TYPE], "application/json");

        let error = json_within(&"abcd", 5, "too big").unwrap_err();
        assert_eq!(
            (error.status, error.code, error.message),
            (StatusCode::PAYLOAD_TOO_LARGE, "resource_limit", "too big")
        );

        let error = bounded_json(&"x".repeat(policy::HTTP_RESPONSE_BYTES)).unwrap_err();
        assert_eq!(error.status, StatusCode::PAYLOAD_TOO_LARGE);
    }
}
