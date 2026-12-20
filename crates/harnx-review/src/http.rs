// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::policy;
use std::sync::{atomic::Ordering, Arc};

use async_trait::async_trait;
use axum::{
    extract::{DefaultBodyLimit, Query, State},
    http::header,
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use serde::{Deserialize, Serialize};

use crate::{
    auth::{AuthorizedRepository, RepoAccess, VerifiedBrowser},
    error::{Error, Result},
    model::{FileRequest, RepoName},
    Service,
};

mod assets;
mod comparison;
use assets::{asset, compare_page, index, runtime_config};
use comparison::{compare_get, compare_post, snapshot_post};

/// Authorizes the raw-content routes for the browser the auth layer verified (`None` when the
/// route ran without one). Machine credentials never authorize these routes.
#[async_trait]
pub trait AccessControl: Send + Sync {
    async fn browser_access(
        &self,
        browser: Option<&VerifiedBrowser>,
        repo: &RepoName,
        requested_ref: Option<&str>,
    ) -> Result<BrowserAccess>;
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

#[derive(Clone)]
pub struct AppState {
    pub service: Arc<Service>,
    pub access: Arc<dyn AccessControl>,
    pub reviews: Option<Arc<crate::reviews::ReviewStore>>,
    /// Local mode: no browser login (the web app hides sign-in).
    pub local: bool,
}
impl AppState {
    /// Marks the state as local mode when `local` holds.
    pub fn local_if(mut self, local: bool) -> Self {
        self.local = local;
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
        // Plan review is local mode only; OAuth mode has no plan routes at all.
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
        .with_state(state)
}

/// The verified browser the auth layer inserted, if the route ran behind one.
pub(crate) type Browser = Option<Extension<VerifiedBrowser>>;

#[derive(Deserialize)]
struct FileQuery {
    locator: String,
}
async fn file_get(
    State(state): State<AppState>,
    browser: Browser,
    Query(query): Query<FileQuery>,
) -> Result<Response> {
    let request = serde_json::from_str(&query.locator)
        .map_err(|_| Error::invalid("invalid file locator JSON"))?;
    file(state, browser, request).await
}
async fn file_post(
    State(state): State<AppState>,
    browser: Browser,
    Json(request): Json<FileRequest>,
) -> Result<Response> {
    file(state, browser, request).await
}
async fn file(state: AppState, browser: Browser, request: FileRequest) -> Result<Response> {
    request.snapshot.validate_locator()?;
    let access = state
        .access
        .browser_access(
            browser.as_deref(),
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
    use axum::http::StatusCode;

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
