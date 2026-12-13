// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{login_required, Auth};
use crate::error::{Error, Result};
use axum::{
    extract::{Request, State},
    http::{header, HeaderMap, HeaderValue, Method},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::{sync::Arc, time::Duration};

pub(super) async fn security(
    State(auth): State<Arc<Auth>>,
    request: Request,
    next: Next,
) -> Response {
    let Ok(_permit) = auth.requests.clone().try_acquire_owned() else {
        return super::unavailable().into_response();
    };
    if request.uri().to_string().len() > crate::policy::HTTP_URL_BYTES {
        return Error::limit("request URL exceeds 64 KiB").into_response();
    }
    let checked = if matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    ) {
        Ok(())
    } else {
        check_mutation(&auth, request.uri().path(), request.headers()).await
    };
    let mut response = match checked {
        Err(error) => error.into_response(),
        Ok(()) => match tokio::time::timeout(
            Duration::from_secs(crate::policy::HTTP_DEADLINE_SECONDS),
            next.run(request),
        )
        .await
        {
            Ok(response) => response,
            Err(_) => super::unavailable().into_response(),
        },
    };
    for (key, value) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
    ] {
        response
            .headers_mut()
            .insert(key, HeaderValue::from_static(value));
    }
    response
}
async fn check_mutation(auth: &Auth, path: &str, headers: &HeaderMap) -> Result<()> {
    let machine_prefix = format!("{}api/machine/", auth.public_base.path());
    if path.starts_with(&machine_prefix) {
        if headers.contains_key(header::COOKIE) {
            return Err(login_required());
        }
        return Ok(()); // Each machine handler still requires its explicit repository+scope gate.
    }
    auth.check_origin(headers)?;
    let key = auth.session_key(headers)?;
    let session = auth
        .storage
        .sessions
        .read::<super::session::BrowserSession>(&key)
        .await?
        .ok_or_else(login_required)?;
    // Logout must work even after access-token expiry or an ambiguous refresh.
    if session.value.expires <= chrono::Utc::now() {
        return Err(login_required());
    }
    auth.check_csrf(headers, &session.value)
}
