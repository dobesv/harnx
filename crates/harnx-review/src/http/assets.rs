// SPDX-License-Identifier: MIT OR Apache-2.0

use super::AppState;
use crate::policy;
use crate::{
    error::{Error, Result},
    model::{validate_path, validate_ref, RepoName},
};
use axum::{extract::Path, response::Html};
use axum::{
    extract::State,
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;

#[derive(Serialize)]
pub(super) struct RuntimeConfig {
    public_base: String,
    api_base: String,
    auth_required: bool,
}
pub(super) async fn runtime_config(State(state): State<AppState>) -> Json<RuntimeConfig> {
    let base = &state.service.cache.config().public_base;
    Json(RuntimeConfig {
        public_base: base.to_string(),
        api_base: format!("{base}api/"),
        auth_required: !state.local,
    })
}
pub(super) async fn compare_page(
    State(state): State<AppState>,
    Path((owner, repo, spec)): Path<(String, String, String)>,
) -> Result<Response> {
    RepoName::new(&owner, &repo)?;
    let refs: Vec<_> = spec.split("...").collect();
    if refs.len() > 2 {
        return Err(Error::invalid("expected base...head"));
    }
    for reference in refs {
        validate_ref(reference)?;
    }
    index(State(state)).await
}
/// Images a plan page may load: its own origin (attachment previews) and inline data. Plan
/// Markdown is agent-written, so a remote image would let it make the reviewer's browser
/// fetch arbitrary URLs.
const PLAN_PAGE_CSP: &str = "img-src 'self' data: blob:";

/// SPA shell for `/plans/<encodeURIComponent(plan url)>`. The path is decoded once, so the
/// `%2F` inside the plan URL's agent segment survives.
pub(super) async fn plan_page(
    State(state): State<AppState>,
    Path(plan): Path<String>,
) -> Result<Response> {
    crate::plan_source::PlanUrl::parse(&plan)?;
    let mut response = index(State(state)).await?;
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        header::HeaderValue::from_static(PLAN_PAGE_CSP),
    );
    Ok(response)
}
pub(super) async fn index(State(state): State<AppState>) -> Result<Response> {
    let base = state.service.cache.config().public_base.as_str();
    let base = base
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;");
    if let Some(root) = &state.service.cache.config().web_assets {
        let asset = serve_asset(root, "index.html").await?;
        let bytes = axum::body::to_bytes(asset.into_body(), policy::HTTP_RESPONSE_BYTES)
            .await
            .map_err(|_| Error::internal())?;
        let mut html = String::from_utf8(bytes.to_vec()).map_err(|_| Error::internal())?;
        let head = html
            .find("<head")
            .and_then(|offset| html[offset..].find('>').map(|n| offset + n + 1))
            .ok_or_else(Error::internal)?;
        html.insert_str(head, &format!("<base href=\"{base}\">"));
        return Ok(Html(html).into_response());
    }
    Ok(Html(format!("<!doctype html><html><head><meta charset=\"utf-8\"><base href=\"{base}\"><title>Harnx review</title></head><body><h1>Harnx review</h1><p>Browser assets not configured. GitHub authentication required for repository content.</p></body></html>")).into_response())
}
pub(super) async fn asset(State(state): State<AppState>, uri: axum::http::Uri) -> Result<Response> {
    let Some(root) = &state.service.cache.config().web_assets else {
        return Err(Error::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "asset not found",
        ));
    };
    let path = uri.path().trim_start_matches('/');
    // Axum nest removes prefix before routing but OriginalUri retains it; this URI is relative.
    serve_asset(root, path).await
}
async fn serve_asset(root: &std::path::Path, relative: &str) -> Result<Response> {
    validate_path(relative)?;
    let root = tokio::fs::canonicalize(root)
        .await
        .map_err(|_| Error::internal())?;
    let path = tokio::fs::canonicalize(root.join(relative))
        .await
        .map_err(|_| Error::new(StatusCode::NOT_FOUND, "not_found", "asset not found"))?;
    if !path.starts_with(&root) {
        return Err(Error::forbidden());
    }
    let metadata = tokio::fs::metadata(&path)
        .await
        .map_err(|_| Error::internal())?;
    if !metadata.is_file() || metadata.len() > policy::HTTP_RESPONSE_BYTES as u64 {
        return Err(Error::limit("asset exceeds 8 MiB"));
    }
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|_| Error::internal())?;
    let mime = match path.extension().and_then(|s| s.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript",
        Some("css") => "text/css",
        Some("json" | "map") => "application/json",
        Some("wasm") => "application/wasm",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("woff2") => "font/woff2",
        _ => "application/octet-stream",
    };
    Ok(([(header::CONTENT_TYPE, mime)], bytes).into_response())
}
