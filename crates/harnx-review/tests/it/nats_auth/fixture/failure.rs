// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{auth_header, OAuthState, TOKEN};
use axum::{
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};

#[derive(Default)]
pub struct Failures {
    pub current: Mutex<Option<Failure>>,
    pub calls: AtomicU64,
    /// Requests whose path contains this never get an answer.
    pub hold: Mutex<Option<&'static str>>,
    /// Signalled each time a request is held.
    pub held: tokio::sync::Notify,
}
pub struct Failure {
    pub service: bool,
    pub path: &'static str,
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
}
impl Failure {
    pub fn forbidden(service: bool, headers: &[(&str, &str)], message: &str) -> Self {
        Self {
            service,
            path: "/commits/",
            status: StatusCode::FORBIDDEN,
            headers: headers
                .iter()
                .map(|(k, v)| (k.parse().unwrap(), v.parse().unwrap()))
                .collect(),
            body: serde_json::json!({"message":message}).to_string(),
        }
    }
}

pub async fn inject(
    State(state): State<Arc<OAuthState>>,
    request: Request,
    next: Next,
) -> Response {
    let hold = *state.failure.hold.lock().unwrap();
    if hold.is_some_and(|path| request.uri().path().contains(path)) {
        state.failure.held.notify_one();
        std::future::pending::<()>().await;
    }
    let failure = state
        .failure
        .current
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|f| {
            (request.uri().path().contains(f.path) && (auth_header(&request) == TOKEN) == f.service)
                .then(|| (f.status, f.headers.clone(), f.body.clone()))
        });
    if let Some(failure) = failure {
        state.failure.calls.fetch_add(1, Ordering::SeqCst);
        failure.into_response()
    } else {
        next.run(request).await
    }
}
