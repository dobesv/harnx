// SPDX-License-Identifier: MIT OR Apache-2.0

mod browser;
pub mod plan;
pub(crate) mod target;

use super::{
    model::ReviewVersion,
    mutation::Written,
    public_view::PublicSubmission,
    submission::{SubmissionRequest, SubmitOutcome, Submitted},
    ReviewStore,
};
use crate::{
    access::AccessMode,
    auth::{BrowserGrant, VerifiedBrowser},
    error::{Error, Result},
    model::{BranchContext, Snapshot},
    Service,
};
use axum::{
    extract::{DefaultBodyLimit, FromRequest, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use std::sync::Arc;
use target::ReviewRoute;

/// State of the browser review routes, shared by hosted and local mode.
#[derive(Clone)]
pub struct ReviewState {
    pub service: Arc<Service>,
    pub store: Arc<ReviewStore>,
    pub access: AccessMode,
}
impl ReviewState {
    pub fn new(service: Arc<Service>, store: Arc<ReviewStore>, access: AccessMode) -> Self {
        Self {
            service,
            store,
            access,
        }
    }
    /// Browser review routes, mounted under the public base prefix.
    pub fn router(self) -> Router {
        let prefix = self.service.cache.config().prefix().to_owned();
        let submissions = Router::new().route(
            "/api/reviews/{repo_id}/{head}/submissions",
            post(browser::submit_unsent),
        );
        mount(&prefix, browser_routes(), submissions).with_state(self)
    }
    pub(super) fn respond(&self, review: ReviewVersion) -> Result<Response> {
        crate::http::bounded_json(&self.present(review))
    }
    /// Stored review and anchor URLs carry the base of whichever instance wrote them: another
    /// local port that may have exited, or a hosted deployment. Responses use this one's base.
    pub(crate) fn present(&self, review: ReviewVersion) -> ReviewVersion {
        review.rebased(self.public_base())
    }
    fn public_base(&self) -> &url::Url {
        &self.service.cache.config().public_base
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
/// The body of a submit. It's the one route whose size limit a reviewer can meet by writing, so the
/// refusal says what the limit is.
struct SubmissionBody(SubmissionRequest);
impl<S: Send + Sync> FromRequest<S> for SubmissionBody {
    type Rejection = Response;
    async fn from_request(request: Request, state: &S) -> std::result::Result<Self, Response> {
        match Json::from_request(request, state).await {
            Ok(Json(body)) => Ok(Self(body)),
            Err(error) if error.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                Err(BODY_TOO_LARGE.into_response())
            }
            Err(error) => Err(error.into_response()),
        }
    }
}
const BODY_TOO_LARGE: Error =
    Error::limit("submit request exceeds 256 KiB; nothing was submitted, so shorten the message");

/// A response that adds fields to the review.
#[derive(serde::Serialize)]
struct ReviewWith<T> {
    #[serde(flatten)]
    version: ReviewVersion,
    #[serde(flatten)]
    more: T,
}
#[derive(serde::Serialize)]
struct CommentCreated {
    comment_id: Option<String>,
    replayed: bool,
}
#[derive(serde::Serialize)]
struct ReplyCreated {
    reply_id: Option<String>,
    replayed: bool,
}
#[derive(serde::Serialize)]
struct SubmissionMade {
    outcome: SubmitOutcome,
    replayed: bool,
    submission: PublicSubmission,
}

impl Written {
    fn comment_response(self, base: &url::Url) -> Result<Response> {
        let more = CommentCreated {
            comment_id: self.id,
            replayed: self.replayed,
        };
        review_with(base, self.version, more)
    }
    fn reply_response(self, base: &url::Url) -> Result<Response> {
        let more = ReplyCreated {
            reply_id: self.id,
            replayed: self.replayed,
        };
        review_with(base, self.version, more)
    }
}
impl Submitted {
    fn response(self, base: &url::Url) -> Result<Response> {
        let more = SubmissionMade {
            outcome: self.outcome,
            replayed: self.replayed,
            submission: self.submission,
        };
        review_with(base, self.version, more)
    }
}
fn review_with(
    base: &url::Url,
    version: ReviewVersion,
    more: impl serde::Serialize,
) -> Result<Response> {
    let version = version.rebased(base);
    crate::http::bounded_json(&ReviewWith { version, more })
}

/// Mounts `routes` with the usual body limit, and `submissions` with its larger one.
fn mount<S: Clone + Send + Sync + 'static>(
    prefix: &str,
    routes: Router<S>,
    submissions: Router<S>,
) -> Router<S> {
    let routes = routes
        .layer(DefaultBodyLimit::max(crate::policy::HTTP_BODY_BYTES))
        .merge(submissions.layer(DefaultBodyLimit::max(crate::policy::SUBMISSION_BODY_BYTES)));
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

async fn open(
    State(api): State<ReviewState>,
    browser: VerifiedBrowser,
    Json(snapshot): Json<Snapshot>,
) -> Result<Response> {
    snapshot.validate_locator()?;
    let grant = api
        .access
        .repository_id(&browser, snapshot.repo.id, Some(&snapshot.head_sha))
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
    browser: &VerifiedBrowser,
    route: &ReviewRoute,
) -> Result<BrowserGrant> {
    let (repo, head) = super::validation::target_parts(&route.target)?;
    let grant = api.access.repository_id(browser, repo, Some(head)).await?;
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
