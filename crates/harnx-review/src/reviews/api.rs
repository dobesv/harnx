// SPDX-License-Identifier: MIT OR Apache-2.0

mod browser;
mod machine;
pub(crate) mod target;

use super::ReviewStore;
use crate::{
    auth::{Auth, BrowserGrant},
    error::Result,
    model::{BranchContext, Snapshot},
    Service,
};
use axum::{
    extract::{DefaultBodyLimit, State},
    http::HeaderMap,
    response::Response,
    routing::{get, post, put},
    Json, Router,
};
use std::sync::Arc;
use target::ReviewRoute;

#[derive(Clone)]
pub struct ReviewApi {
    pub service: Arc<Service>,
    pub auth: Arc<Auth>,
    pub store: Arc<ReviewStore>,
}
impl ReviewApi {
    /// Merge before Auth::protect. Machine handlers still explicitly enforce immutable repo scopes.
    pub fn router(self) -> Router {
        let prefix = self.service.cache.config().prefix();
        let routes = Router::new()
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
            .route("/api/machine/url", post(machine::url))
            .route("/api/machine/reviews/{repo_id}/{head}", get(machine::read))
            .route(
                "/api/machine/reviews/{repo_id}/{head}/comments/{comment_id}/replies",
                post(machine::reply),
            )
            .route(
                "/api/machine/reviews/{repo_id}/{head}/comments/{comment_id}/completed",
                put(machine::complete),
            )
            .layer(DefaultBodyLimit::max(crate::policy::HTTP_BODY_BYTES));
        let mounted = if prefix.is_empty() {
            routes
        } else {
            Router::new().nest(prefix, routes)
        };
        mounted.with_state(self)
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
async fn open(
    State(api): State<ReviewApi>,
    headers: HeaderMap,
    Json(snapshot): Json<Snapshot>,
) -> Result<Response> {
    snapshot.validate_locator()?;
    let grant = api
        .auth
        .browser_mutation_id(&headers, snapshot.repo.id, Some(&snapshot.head_sha))
        .await?;
    let (_handle, _) = api
        .service
        .verified_snapshot(&snapshot, grant.repository.id)
        .await?;
    let url = api.snapshot_url(&snapshot)?;
    let review = api
        .store
        .open_review(&snapshot.review_target(), &grant.repository, &url)
        .await?;
    crate::http::bounded_json(&review)
}

pub(super) async fn browser_gate(
    api: &ReviewApi,
    headers: &HeaderMap,
    route: &ReviewRoute,
    mutation: bool,
) -> Result<BrowserGrant> {
    let (repo, head) = super::validation::target_parts(&route.target)?;
    let grant = if mutation {
        api.auth
            .browser_mutation_id(headers, repo, Some(head))
            .await?
    } else {
        api.auth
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
