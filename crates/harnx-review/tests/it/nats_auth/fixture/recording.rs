// SPDX-License-Identifier: MIT OR Apache-2.0

//! Records every request the GitHub mock receives, so request-budget tests can
//! count GitHub traffic by route and credential side.

use super::{OAuthState, TOKEN};
use axum::{
    body::{to_bytes, Body},
    extract::{Request, State},
    http::header,
    middleware::Next,
    response::Response,
};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct GithubRequest {
    pub method: String,
    pub path: String,
    /// The backend credential (PAT or installation token) made the request;
    /// otherwise it carried a user token or no token.
    pub backend: bool,
    /// GraphQL operation name, e.g. `VerifyCommit` or `ListHeads`.
    pub operation: Option<String>,
}

impl GithubRequest {
    /// Route template with the credential side, e.g.
    /// `backend GET /repos/{owner}/{repo}/commits/{ref}`.
    pub fn route(&self) -> String {
        let side = if self.backend { "backend" } else { "user" };
        let template = match &self.operation {
            Some(operation) => format!("POST /graphql {operation}"),
            None => format!("{} {}", self.method, template(&self.path)),
        };
        format!("{side} {template}")
    }
}

fn template(path: &str) -> String {
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match segments.as_slice() {
        ["repositories", _] => "/repositories/{id}".into(),
        ["repos", _, _] => "/repos/{owner}/{repo}".into(),
        ["repos", _, _, "commits", ..] => "/repos/{owner}/{repo}/commits/{ref}".into(),
        ["repos", _, _, rest @ ..] => format!("/repos/{{owner}}/{{repo}}/{}", rest.join("/")),
        ["app", "installations", _, "access_tokens"] => {
            "/app/installations/{id}/access_tokens".into()
        }
        _ => path.into(),
    }
}

fn operation(bytes: &[u8]) -> Option<String> {
    let body: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let query = body["query"].as_str()?.trim_start();
    let name = query
        .strip_prefix("query ")?
        .split(['(', ' ', '{'])
        .next()?;
    Some(name.to_owned())
}

pub async fn record(
    State(state): State<Arc<OAuthState>>,
    request: Request,
    next: Next,
) -> Response {
    let (parts, body) = request.into_parts();
    let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
    let backend = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        == Some(TOKEN);
    let path = parts.uri.path().to_owned();
    let operation = (path == "/graphql").then(|| operation(&bytes)).flatten();
    state.log.lock().unwrap().push(GithubRequest {
        method: parts.method.to_string(),
        path,
        backend,
        operation,
    });
    next.run(Request::from_parts(parts, Body::from(bytes)))
        .await
}
