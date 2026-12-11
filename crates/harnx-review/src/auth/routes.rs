// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{config::AUTH_RECORD_BYTES, login_required, Auth};
use crate::error::{Error, Result};
use axum::{
    extract::{rejection::QueryRejection, DefaultBodyLimit, Query, State},
    http::{header, HeaderMap},
    middleware,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub(super) fn protect(auth: Arc<Auth>, app: Router) -> Router {
    let prefix = auth.public_base.path().trim_end_matches('/');
    let routes = Router::new()
        .route(&format!("{prefix}/auth/login"), get(login))
        .route(&format!("{prefix}/auth/callback"), get(callback))
        .route(&format!("{prefix}/auth/logout"), post(logout))
        .route(&format!("{prefix}/api/auth/session"), get(identity))
        .layer(DefaultBodyLimit::max(AUTH_RECORD_BYTES))
        .with_state(auth.clone());
    app.merge(routes).layer(middleware::from_fn_with_state(
        auth,
        super::security::security,
    ))
}
#[derive(Deserialize)]
struct LoginQuery {
    return_to: Option<String>,
}
async fn login(State(auth): State<Arc<Auth>>, Query(query): Query<LoginQuery>) -> Result<Response> {
    let flow = auth.start_flow(query.return_to.as_deref()).await?;
    let mut response = Redirect::to(&flow.url).into_response();
    response.headers_mut().append(
        header::SET_COOKIE,
        auth.cookie(
            &auth.flow_cookie_name,
            &flow.binding,
            auth.policy.flow_ttl.as_secs(),
        )?,
    );
    Ok(response)
}
#[derive(Deserialize)]
struct CallbackQuery {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
}
async fn callback(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    query: std::result::Result<Query<CallbackQuery>, QueryRejection>,
) -> Response {
    let result = callback_result(&auth, &headers, query).await;
    let mut response = match result {
        Ok(completed) => callback_success(&auth, completed),
        Err(error) => error.into_response(),
    };
    clear_flow_cookie(&auth, &mut response);
    response
}
fn callback_success(auth: &Auth, completed: super::flow::CompletedFlow) -> Response {
    let mut response = Redirect::to(&completed.return_to).into_response();
    match auth.cookie(
        &auth.cookie_name,
        &completed.session_token,
        auth.policy.session_ttl.as_secs(),
    ) {
        Ok(cookie) => {
            response.headers_mut().append(header::SET_COOKIE, cookie);
            response
        }
        Err(error) => error.into_response(),
    }
}
async fn logout(State(auth): State<Arc<Auth>>, headers: HeaderMap) -> Result<Response> {
    let key = auth.session_key(&headers)?;
    auth.revoke(&key).await?;
    let mut response = axum::http::StatusCode::NO_CONTENT.into_response();
    response
        .headers_mut()
        .append(header::SET_COOKIE, auth.cookie(&auth.cookie_name, "", 0)?);
    Ok(response)
}
async fn identity(State(auth): State<Arc<Auth>>, headers: HeaderMap) -> Result<Response> {
    let session = auth.session(&headers).await?;
    #[derive(Serialize)]
    struct BrowserIdentity<'a> {
        actor: &'a super::BrowserActor,
        csrf_token: &'a str,
        expires_at: chrono::DateTime<chrono::Utc>,
    }
    Ok(Json(BrowserIdentity {
        actor: &session.version.value.actor,
        csrf_token: session.version.value.csrf.expose(),
        expires_at: session.version.value.expires,
    })
    .into_response())
}

fn clear_flow_cookie(auth: &Auth, response: &mut Response) {
    let cookie = auth.cookie(&auth.flow_cookie_name, "", 0);
    if let Ok(cookie) = cookie {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
}

impl Auth {
    /// Mount auth routes and CSRF enforcement around the complete prefixed service router.
    pub fn protect(self: &Arc<Self>, app: Router) -> Router {
        protect(self.clone(), app)
    }
}

async fn callback_result(
    auth: &Auth,
    headers: &HeaderMap,
    query: std::result::Result<Query<CallbackQuery>, QueryRejection>,
) -> Result<super::flow::CompletedFlow> {
    let Query(query) = query.map_err(|_| Error::invalid("invalid OAuth callback query"))?;
    let state = query.state.ok_or_else(login_required)?;
    auth.finish_flow(
        headers,
        &state,
        query.code.as_deref(),
        query.error.is_some(),
    )
    .await
}
