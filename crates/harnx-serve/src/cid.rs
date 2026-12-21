use anyhow::{bail, Context, Result};
use bytes::Bytes;
use harnx_core::cid_url::CidUrl;
use http::{Method, StatusCode};
use hyper::{body::Incoming, Response};
use log::debug;

use crate::attachment_origin::REFRESH_QUERY;
use crate::{nats_access::serve_nats_jetstream, AppResponse, Server};

pub(crate) const CID_CONTENT_SECURITY_POLICY: &str =
    "default-src 'none'; img-src 'self'; style-src 'unsafe-inline'; sandbox";

pub(crate) enum ResourceRoute {
    Cid,
    Agent,
}

impl ResourceRoute {
    pub(crate) fn metric_name(&self) -> &'static str {
        match self {
            Self::Cid => "/v1/cid/*",
            Self::Agent => "/v1/agents/*",
        }
    }
}

pub(crate) fn resource_route(path: &str) -> Option<ResourceRoute> {
    if path.starts_with("/v1/cid/") {
        return Some(ResourceRoute::Cid);
    }
    if path.starts_with("/v1/agents/") {
        return Some(ResourceRoute::Agent);
    }
    None
}

impl Server {
    pub(crate) async fn handle_resource_route(
        &self,
        req: hyper::Request<Incoming>,
        route: ResourceRoute,
    ) -> Result<AppResponse> {
        match route {
            ResourceRoute::Cid => self.get_cid_blob(req).await,
            ResourceRoute::Agent => self.handle_agent_tree(req).await,
        }
    }

    pub(crate) async fn get_cid_blob<B>(&self, req: hyper::Request<B>) -> Result<AppResponse> {
        if req.method() != Method::GET {
            bail!("Method Not Allowed");
        }
        let protected = self.access_rules.is_some();
        let Some(url) = parse_cid_path(req.uri().path()) else {
            return cid_error_response(StatusCode::BAD_REQUEST, "malformed cid URL", protected);
        };
        // Authorization precedes blob reads and conditional responses.
        if !self.can_access_cid(&req, &url).await {
            return cid_error_response(StatusCode::NOT_FOUND, "cid blob not found", protected);
        }
        let jetstream =
            serve_nats_jetstream(&self.config, self.config.default_cluster_key()).await?;
        let resolved = match harnx_blob_store::resolve(&jetstream, &url).await {
            Ok(resolved) => resolved,
            Err(error) => {
                debug!("CID blob resolution failed for {url}: {error:#}");
                return cid_error_response(StatusCode::NOT_FOUND, "cid blob not found", protected);
            }
        };
        let preview = match req.uri().query() {
            Some("preview" | "preview=2") => true,
            // The expired-link bounce. Only a server with an attachment
            // origin treats it as a preview; anything else, including older
            // versions, serves a sandboxed download, so a rollout or rollback
            // can't land an isolated tab on primary-origin HTML.
            Some(REFRESH_QUERY) => self.attachment_origin.is_some(),
            _ => false,
        };
        // With an attachment origin, a preview of anything off the allowlist
        // goes there instead of running on this origin. The request is
        // already authorized, so the signed link carries that decision.
        if let Some(origin) = &self.attachment_origin {
            if preview && !preview_allowed_on_primary(&resolved.mime_type) {
                return attachment_redirect(&origin.signed_url(&url));
            }
        }
        cid_blob_response(req.headers(), resolved, protected, preview)
    }

    async fn can_access_cid<B>(&self, req: &hyper::Request<B>, url: &CidUrl) -> bool {
        let Some((rules, identities)) = self.access(req) else {
            return true;
        };
        // The blob route serves from the default cluster, so the source owner
        // is read there too; prompt ingress passes its destination cluster.
        let cluster = self.config.default_cluster_key();
        let store = match crate::session_access::open_session_metadata_readonly(
            &self.config,
            cluster,
        )
        .await
        {
            Ok(Some(store)) => store,
            // No session metadata exists yet: no source is attributable, so
            // fail closed with the same 404 the blob route already returns
            // when the broker is down.
            Ok(None) => return false,
            Err(error) => {
                log::warn!(
                    "CID authorization in cluster '{cluster}' could not read session metadata: {}",
                    crate::nats_access::sanitized_error_chain(&error)
                );
                return false;
            }
        };
        let caller = identities.caller();
        let check = crate::session_access::SourceCheck {
            store: &store,
            rules,
            caller: caller.view(),
            cluster,
            default_cluster: self.config.default_cluster_for_display(),
        };
        matches!(
            check.access(url).await,
            crate::session_access::SourceAccess::Authorized
        )
    }
}

fn parse_cid_path(path: &str) -> Option<CidUrl> {
    let encoded = path.strip_prefix("/v1/cid/")?;
    let decoded = percent_encoding::percent_decode_str(encoded)
        .decode_utf8()
        .ok()?;
    CidUrl::parse(&decoded).ok()
}

fn cid_blob_response(
    request_headers: &http::HeaderMap,
    resolved: harnx_blob_store::ResolvedBlob,
    protected: bool,
    preview: bool,
) -> Result<AppResponse> {
    let etag = resolved.etag.as_deref().map(|value| format!("\"{value}\""));
    let cache_control = if protected {
        "private, no-store"
    } else if resolved.immutable {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let not_modified = !resolved.immutable
        && etag
            .as_deref()
            .is_some_and(|etag| if_none_match(request_headers, etag));
    let status = if not_modified {
        StatusCode::NOT_MODIFIED
    } else {
        StatusCode::OK
    };
    let body = if not_modified {
        Bytes::new()
    } else {
        Bytes::from(resolved.bytes)
    };
    let (disposition, policy) = cid_presentation(&resolved.mime_type, preview);
    let mut response = Response::builder()
        .status(status)
        .header("X-Content-Type-Options", "nosniff")
        .header(http::header::CACHE_CONTROL, cache_control)
        .body(crate::full_body(body))?;
    if let Some(policy) = policy {
        response.headers_mut().insert(
            "Content-Security-Policy",
            http::HeaderValue::from_static(policy),
        );
    }
    if let Some(etag) = etag {
        response.headers_mut().insert(
            http::header::ETAG,
            http::HeaderValue::from_str(&etag).context("build CID ETag header")?,
        );
    }
    if !not_modified {
        response.headers_mut().insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_str(&resolved.mime_type)
                .context("build CID Content-Type header")?,
        );
        response.headers_mut().insert(
            http::header::CONTENT_DISPOSITION,
            http::HeaderValue::from_static(disposition),
        );
    }
    Ok(response)
}

fn cid_presentation(mime: &str, preview: bool) -> (&'static str, Option<&'static str>) {
    let base = mime.split(';').next().unwrap_or_default().trim();
    if preview && base.eq_ignore_ascii_case("text/html") {
        return ("inline", None);
    }
    (
        cid_content_disposition(mime),
        Some(CID_CONTENT_SECURITY_POLICY),
    )
}

/// Types a preview keeps serving from the primary origin when an attachment
/// origin is configured: raster images, the text types the web UI fetches
/// in-page (served as sandboxed `attachment`) and structured-data formats.
/// Everything else, including `text/html`, SVG, PDF and unknown types,
/// previews on the attachment origin.
pub(crate) fn preview_allowed_on_primary(mime: &str) -> bool {
    let base = mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "image/png"
        | "image/jpeg"
        | "image/gif"
        | "image/webp"
        | "application/json"
        | "application/ld+json"
        | "application/xml"
        | "application/yaml"
        | "application/x-yaml"
        | "application/toml" => true,
        "text/html" => false,
        other => other.starts_with("text/"),
    }
}

/// `303 See Other` to a signed attachment-origin link. The link is a
/// short-lived credential, so the redirect is never cached and never leaks
/// the primary URL as a referrer.
fn attachment_redirect(location: &str) -> Result<AppResponse> {
    let response = Response::builder()
        .status(StatusCode::SEE_OTHER)
        .header(http::header::LOCATION, location)
        .header(http::header::CACHE_CONTROL, "private, no-store")
        .header("Referrer-Policy", "no-referrer")
        .header("X-Content-Type-Options", "nosniff")
        .header("Content-Security-Policy", CID_CONTENT_SECURITY_POLICY)
        .body(crate::full_body(Bytes::new()))?;
    Ok(response)
}

fn if_none_match(headers: &http::HeaderMap, etag: &str) -> bool {
    headers
        .get(http::header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.split(',').any(|candidate| candidate.trim() == etag))
}

pub(crate) fn cid_content_disposition(mime_type: &str) -> &'static str {
    let media_type = mime_type.split(';').next().unwrap_or_default().trim();
    // Inline allowlist matches attachments.rs::is_inline_image_mime.
    // Raster images only; SVG is excluded because it can embed scripts.
    let safe_image = matches!(
        media_type.to_ascii_lowercase().as_str(),
        "image/jpeg" | "image/png" | "image/gif" | "image/webp"
    );
    if media_type.eq_ignore_ascii_case("text/plain") || safe_image {
        "inline"
    } else {
        "attachment"
    }
}

fn cid_error_response(status: StatusCode, message: &str, protected: bool) -> Result<AppResponse> {
    let response = Response::builder()
        .status(status)
        .header("Content-Type", "text/plain; charset=utf-8")
        .header("X-Content-Type-Options", "nosniff")
        .header("Content-Security-Policy", CID_CONTENT_SECURITY_POLICY)
        .header(
            http::header::CACHE_CONTROL,
            if protected {
                "private, no-store"
            } else {
                "no-store"
            },
        )
        .body(crate::full_body(Bytes::copy_from_slice(message.as_bytes())))?;
    Ok(response)
}
