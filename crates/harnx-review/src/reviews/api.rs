// SPDX-License-Identifier: MIT OR Apache-2.0

mod browser;
mod machine;
pub mod plan;
pub(crate) mod target;

use super::{model::ReviewVersion, ReviewStore};
use crate::{
    auth::{Auth, BrowserGrant},
    error::Result,
    model::{BranchContext, Snapshot},
    Service,
};
use async_trait::async_trait;
use axum::{
    extract::{DefaultBodyLimit, State},
    http::HeaderMap,
    response::Response,
    routing::{get, post, put},
    Json, Router,
};
use std::sync::Arc;
use target::ReviewRoute;

/// Browser authorization for the review routes: OAuth sessions when hosted, the process's own
/// GitHub identity in local mode. Grants carry the repository proven readable for this request.
#[async_trait]
pub trait ReviewAccess: Send + Sync {
    async fn browser_repository_id(
        &self,
        headers: &HeaderMap,
        repo_id: u64,
        reference: Option<&str>,
    ) -> Result<BrowserGrant>;
    /// Like [`Self::browser_repository_id`], after the mode's origin and CSRF checks.
    async fn browser_mutation_id(
        &self,
        headers: &HeaderMap,
        repo_id: u64,
        reference: Option<&str>,
    ) -> Result<BrowserGrant>;
}
#[async_trait]
impl ReviewAccess for Auth {
    async fn browser_repository_id(
        &self,
        headers: &HeaderMap,
        repo_id: u64,
        reference: Option<&str>,
    ) -> Result<BrowserGrant> {
        Auth::browser_repository_id(self, headers, repo_id, reference).await
    }
    async fn browser_mutation_id(
        &self,
        headers: &HeaderMap,
        repo_id: u64,
        reference: Option<&str>,
    ) -> Result<BrowserGrant> {
        Auth::browser_mutation_id(self, headers, repo_id, reference).await
    }
}

/// State of the browser review routes, shared by hosted and local mode.
#[derive(Clone)]
pub struct ReviewState {
    pub service: Arc<Service>,
    pub store: Arc<ReviewStore>,
    pub access: Arc<dyn ReviewAccess>,
}
impl ReviewState {
    /// Browser review routes only (no machine API), mounted under the public base prefix.
    pub fn router(self) -> Router {
        let prefix = self.service.cache.config().prefix().to_owned();
        mount(&prefix, browser_routes()).with_state(self)
    }
    pub(super) fn respond(&self, review: ReviewVersion) -> Result<Response> {
        crate::http::bounded_json(&self.present(review))
    }
    /// Stored review and anchor URLs carry the base of whichever instance wrote them: another
    /// local port that may have exited, or a hosted deployment. Responses use this one's base.
    pub(crate) fn present(&self, review: ReviewVersion) -> ReviewVersion {
        review.rebased(&self.service.cache.config().public_base)
    }
    pub(super) fn snapshot_url(&self, snapshot: &Snapshot) -> Result<String> {
        self.service.snapshot_url(
            snapshot,
            &BranchContext {
                base: None,
                head: None,
                remote_head_matches_pin: false,
            },
        )
    }
}
fn mount<S: Clone + Send + Sync + 'static>(prefix: &str, routes: Router<S>) -> Router<S> {
    let routes = routes.layer(DefaultBodyLimit::max(crate::policy::HTTP_BODY_BYTES));
    if prefix.is_empty() {
        routes
    } else {
        Router::new().nest(prefix, routes)
    }
}
fn browser_routes() -> Router<ReviewState> {
    Router::new()
        .route("/api/reviews/open", post(open))
        .route("/api/reviews/{repo_id}/{head}", get(browser::read))
        .route(
            "/api/reviews/{repo_id}/{head}/comments",
            post(browser::create),
        )
        .route(
            "/api/reviews/{repo_id}/{head}/comments/{comment_id}",
            axum::routing::patch(browser::edit).delete(browser::delete),
        )
        .route(
            "/api/reviews/{repo_id}/{head}/comments/{comment_id}/replies",
            post(browser::reply),
        )
        .route(
            "/api/reviews/{repo_id}/{head}/comments/{comment_id}/completed",
            put(browser::complete),
        )
        .route(
            "/api/reviews/{repo_id}/{head}/submit",
            post(browser::submit),
        )
        .route(
            "/api/reviews/{repo_id}/{head}/viewed",
            get(browser::viewed).put(browser::put_viewed),
        )
        .route(
            "/api/reviews/{repo_id}/{head}/events",
            get(super::events::events),
        )
}

#[derive(Clone)]
pub struct ReviewApi {
    pub service: Arc<Service>,
    pub auth: Arc<Auth>,
    pub store: Arc<ReviewStore>,
}
impl ReviewApi {
    /// Merge before Auth::protect. Machine handlers still explicitly enforce immutable repo scopes.
    pub fn router(self) -> Router {
        let prefix = self.service.cache.config().prefix().to_owned();
        let machine = Router::new()
            .route("/api/machine/url", post(machine::url))
            .route("/api/machine/reviews/{repo_id}/{head}", get(machine::read))
            .route(
                "/api/machine/reviews/{repo_id}/{head}/comments/{comment_id}/replies",
                post(machine::reply),
            )
            .route(
                "/api/machine/reviews/{repo_id}/{head}/comments/{comment_id}/completed",
                put(machine::complete),
            );
        ReviewState::from(&self)
            .router()
            .merge(mount(&prefix, machine).with_state(self))
    }
}
/// Hosted browser routes: Auth decides access and URLs use the configured public base.
impl From<&ReviewApi> for ReviewState {
    fn from(api: &ReviewApi) -> Self {
        Self {
            service: Arc::clone(&api.service),
            store: Arc::clone(&api.store),
            access: api.auth.clone(),
        }
    }
}

async fn open(
    State(api): State<ReviewState>,
    headers: HeaderMap,
    Json(snapshot): Json<Snapshot>,
) -> Result<Response> {
    snapshot.validate_locator()?;
    let grant = api
        .access
        .browser_mutation_id(&headers, snapshot.repo.id, Some(&snapshot.head_sha))
        .await?;
    // The gate authorized by id; a submitted locator name that differs from the canonical name
    // is re-authorized by name inside the service and must resolve to the same id.
    let (_handle, _) = api
        .service
        .verified_snapshot_with(&snapshot, grant.repo_access())
        .await?;
    let url = api.snapshot_url(&snapshot)?;
    let review = api
        .store
        .open_review(&snapshot.review_target(), &grant.repository, &url)
        .await?;
    api.respond(review)
}

pub(super) async fn browser_gate(
    api: &ReviewState,
    headers: &HeaderMap,
    route: &ReviewRoute,
    mutation: bool,
) -> Result<BrowserGrant> {
    let (repo, head) = super::validation::target_parts(&route.target)?;
    let grant = if mutation {
        api.access
            .browser_mutation_id(headers, repo, Some(head))
            .await?
    } else {
        api.access
            .browser_repository_id(headers, repo, Some(head))
            .await?
    };
    if !matches!(route.target, crate::model::ReviewTarget::Commit { .. }) {
        let config = api.service.cache.config();
        if config.source_mode != crate::config::SourceMode::ConfiguredLocal {
            return Err(crate::error::Error::invalid(
                "local sources disabled in github-only mode",
            ));
        }
        // Retained annotations require the configured id, not a live checkout or the old name.
        if !config
            .local_repos
            .iter()
            .any(|mapping| mapping.expected_id == repo)
        {
            return Err(crate::error::Error::forbidden());
        }
    }
    Ok(grant)
}

impl ReviewApi {
    pub fn protected_router(self) -> Router {
        let auth = self.auth.clone();
        let state = crate::http::AppState::new(self.service.clone(), auth.clone())
            .with_reviews(self.store.clone());
        auth.protect(crate::http::router(state).merge(self.router()))
    }
}
