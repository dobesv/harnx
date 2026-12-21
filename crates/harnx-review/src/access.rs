// SPDX-License-Identifier: MIT OR Apache-2.0

//! How browsers are authorized: the one difference between local and OAuth mode.
//!
//! Both modes mount the same routes behind the same outer bounds layer
//! ([`crate::listener::Bounds`]). [`AccessMode::protect`] adds the mode's session routes and one
//! auth layer that runs the mode's checks once per request. Routes under `/api/` (except
//! `/api/config`) get the [`VerifiedBrowser`] that layer inserted and never repeat its checks.

use crate::{
    auth::{login_required, Auth, BrowserGrant, VerifiedBrowser},
    error::Result,
    http::{AccessControl, BrowserAccess},
    local::LocalAccess,
    model::RepoName,
};
use async_trait::async_trait;
use axum::{
    extract::{Request, State},
    http::{HeaderMap, Method},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use std::sync::Arc;

#[derive(Clone)]
pub enum AccessMode {
    /// No browser login: every request acts as the owner of the service token.
    Local(Arc<LocalAccess>),
    /// Browsers sign in with GitHub OAuth and act as themselves.
    OAuth(Arc<Auth>),
}

impl AccessMode {
    /// Whether browsers sign in; the web app hides sign-in otherwise.
    pub fn auth_required(&self) -> bool {
        matches!(self, Self::OAuth(_))
    }

    pub fn local(&self) -> Option<&Arc<LocalAccess>> {
        match self {
            Self::Local(access) => Some(access),
            Self::OAuth(_) => None,
        }
    }

    /// Whether tools may act yet: local mode needs the token owner resolved; OAuth mode has no
    /// process-wide identity to wait for.
    pub fn ready(&self) -> Result<()> {
        match self {
            Self::Local(access) => access.actor().map(drop),
            Self::OAuth(_) => Ok(()),
        }
    }

    /// Adds the mode's session routes to `app` and wraps everything in the mode's auth layer.
    /// `prefix` is the public base path without its trailing slash.
    pub fn protect(&self, prefix: &str, app: Router) -> Router {
        let routes = match self {
            Self::Local(access) => Router::new()
                .route(&format!("{prefix}/api/auth/session"), get(local_session))
                .with_state(access.clone()),
            Self::OAuth(auth) => auth.routes(prefix),
        };
        let paths = Arc::new(Paths {
            api: format!("{prefix}/api/"),
            config: format!("{prefix}/api/config"),
        });
        app.merge(routes).layer(middleware::from_fn_with_state(
            (self.clone(), paths),
            authenticate,
        ))
    }

    async fn check_request(
        &self,
        method: &Method,
        api: bool,
        protected: bool,
        headers: &HeaderMap,
    ) -> Result<Option<VerifiedBrowser>> {
        match self {
            Self::Local(access) => access.check_request(method, api, protected, headers),
            Self::OAuth(auth) => {
                let mutation = !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
                auth.check_request(mutation, protected, headers).await
            }
        }
    }

    /// Verifies the browser again without a request, for long-lived event streams that
    /// recheck access while they run.
    pub async fn reverify(&self, headers: &HeaderMap) -> Result<VerifiedBrowser> {
        match self {
            Self::Local(access) => Ok(VerifiedBrowser::local(access.actor()?)),
            Self::OAuth(auth) => auth.verify(headers, false).await,
        }
    }

    /// The verified browser reads the repository with immutable id `repo_id`.
    pub async fn repository_id(
        &self,
        browser: &VerifiedBrowser,
        repo_id: u64,
        reference: Option<&str>,
    ) -> Result<BrowserGrant> {
        match self {
            Self::Local(access) => access.repository_id(repo_id, reference).await,
            Self::OAuth(auth) => auth.repository_id(browser, repo_id, reference).await,
        }
    }

    /// The verified browser reads the repository named `repo`.
    pub async fn repository(
        &self,
        browser: &VerifiedBrowser,
        repo: &RepoName,
        reference: Option<&str>,
    ) -> Result<BrowserGrant> {
        match self {
            Self::Local(access) => access.repository(repo, reference).await,
            Self::OAuth(auth) => auth.repository(browser, repo, reference).await,
        }
    }
}

#[async_trait]
impl AccessControl for AccessMode {
    async fn browser_access(
        &self,
        browser: Option<&VerifiedBrowser>,
        repo: &RepoName,
        requested_ref: Option<&str>,
    ) -> Result<BrowserAccess> {
        let browser = browser.ok_or_else(login_required)?;
        let grant = self.repository(browser, repo, requested_ref).await?;
        Ok(match grant.authorized {
            Some(proof) => BrowserAccess::Proven(proof),
            None => BrowserAccess::Checked(grant.repository.id),
        })
    }

    fn auth_required(&self) -> bool {
        // The inherent method: resolution prefers it over this trait method.
        AccessMode::auth_required(self)
    }
}

struct Paths {
    api: String,
    config: String,
}

async fn authenticate(
    State((mode, paths)): State<(AccessMode, Arc<Paths>)>,
    mut request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    let api = path.starts_with(&paths.api);
    let protected = api && path != paths.config;
    let checked = mode
        .check_request(request.method(), api, protected, request.headers())
        .await;
    match checked {
        Ok(Some(browser)) => {
            request.extensions_mut().insert(browser);
            next.run(request).await
        }
        Ok(None) => next.run(request).await,
        Err(error) => error.into_response(),
    }
}

async fn local_session(
    State(access): State<Arc<LocalAccess>>,
    browser: VerifiedBrowser,
) -> Response {
    Json(serde_json::json!({
        "actor": browser.actor(),
        "csrf_token": access.guard.csrf_token(),
        // The token owner never changes while the process runs; report a rolling expiry so the
        // client's refresh logic keeps working.
        "expires_at": chrono::Utc::now() + chrono::Duration::hours(12),
    }))
    .into_response()
}
