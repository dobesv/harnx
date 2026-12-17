// SPDX-License-Identifier: MIT OR Apache-2.0

use super::access::LocalAccess;
use crate::{error::Error, reviews::api::plan::SameOriginFraming};
use axum::{
    extract::{Request, State},
    http::{header, HeaderValue},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use std::{sync::Arc, time::Duration};

/// Adds the session route and wraps `app` with the local host, origin and CSRF checks.
pub(super) fn protect(access: Arc<LocalAccess>, prefix: &str, app: Router) -> Router {
    let session = Router::new()
        .route(&format!("{prefix}/api/auth/session"), get(session))
        .with_state(access.clone());
    let api_prefix: Arc<str> = format!("{prefix}/api/").into();
    app.merge(session).layer(middleware::from_fn_with_state(
        (access, api_prefix),
        security,
    ))
}

async fn session(State(access): State<Arc<LocalAccess>>) -> Response {
    let actor = match access.actor() {
        Ok(actor) => actor,
        Err(error) => return error.into_response(),
    };
    Json(serde_json::json!({
        "actor": actor,
        "csrf_token": access.guard.csrf_token(),
        // The token owner never changes while the process runs; report a rolling expiry so the
        // client's refresh logic keeps working.
        "expires_at": chrono::Utc::now() + chrono::Duration::hours(12),
    }))
    .into_response()
}

async fn security(
    State((access, api_prefix)): State<(Arc<LocalAccess>, Arc<str>)>,
    request: Request,
    next: Next,
) -> Response {
    let api = request.uri().path().starts_with(&*api_prefix);
    let checked = access.guard.check(request.method(), api, request.headers());
    let mut response = match checked {
        Err(error) => error.into_response(),
        Ok(()) => match tokio::time::timeout(
            Duration::from_secs(crate::policy::HTTP_DEADLINE_SECONDS),
            next.run(request),
        )
        .await
        {
            Ok(response) => response,
            Err(_) => Error::new(
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "request deadline exceeded",
            )
            .into_response(),
        },
    };
    // Only the plan attachment preview may be framed, and only by this origin's review page.
    let framing = if response.extensions().get::<SameOriginFraming>().is_some() {
        "SAMEORIGIN"
    } else {
        "DENY"
    };
    for (key, value) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, framing),
    ] {
        response
            .headers_mut()
            .insert(key, HeaderValue::from_static(value));
    }
    response
}
