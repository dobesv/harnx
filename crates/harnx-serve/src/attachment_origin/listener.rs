// SPDX-License-Identifier: MIT OR Apache-2.0

//! Request handling for the attachment listener.
//!
//! The only route is `GET`/`HEAD /v1/cid/<exp>/<sig>/<encoded-cid>`. The
//! signed path is the credential, so the listener checks no identity and no
//! access rules, adds no CORS headers and never logs the path. Every
//! response, including errors, carries [`ATTACHMENT_HEADERS`].

use bytes::Bytes;
use harnx_core::cid_url::CidUrl;
use http::{header, HeaderValue, Method, StatusCode};
use hyper::Response;
use log::{debug, info, warn};

mod signed_path;

use super::{AttachmentOrigin, Verdict};
use crate::{nats_access::serve_nats_jetstream, AppResponse, Server};
pub(crate) use signed_path::host_matches;
use signed_path::parse_signed_path;

/// Headers on every attachment-listener response. No `sandbox`: HTML
/// mockups need scripts and storage, and this origin holds nothing else.
pub const ATTACHMENT_HEADERS: [(&str, &str); 5] = [
    ("content-security-policy", "frame-ancestors 'none'"),
    ("x-frame-options", "DENY"),
    ("referrer-policy", "no-referrer"),
    ("x-content-type-options", "nosniff"),
    ("cache-control", "private, no-store"),
];

/// Metric route label for every attachment-listener request. Fixed, so the
/// signed path never reaches metrics, and distinct from the primary's
/// `/v1/cid/*`.
const METRIC_ROUTE: &str = "attachments:/v1/cid/*";

/// Answer one attachment-listener request. Logs and records metrics with only
/// the method, the status and a redacted path, never the signed path.
pub(crate) async fn serve<B>(
    server: &Server,
    origin: &AttachmentOrigin,
    req: hyper::Request<B>,
) -> AppResponse {
    let started = std::time::Instant::now();
    let method = req.method().clone();
    let response = respond(server, origin, &req).await;
    let status = response.status().as_u16();
    info!("attachments: {method} /v1/cid/<redacted> {status}");
    harnx_metrics::record_http_request(method.as_str(), METRIC_ROUTE, status, started.elapsed());
    response
}

async fn respond<B>(
    server: &Server,
    origin: &AttachmentOrigin,
    req: &hyper::Request<B>,
) -> AppResponse {
    if !host_matches(req, origin) {
        return plain(StatusCode::NOT_FOUND, "not found");
    }
    let Some(rest) = req.uri().path().strip_prefix("/v1/cid/") else {
        return plain(StatusCode::NOT_FOUND, "not found");
    };
    if req.method() != Method::GET && req.method() != Method::HEAD {
        let mut response = plain(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return response;
    }
    let Some((exp, sig, cid)) = parse_signed_path(rest) else {
        return plain(StatusCode::NOT_FOUND, "not found");
    };
    match origin.verify(exp, sig, &cid.to_string(), origin.now()) {
        Verdict::Invalid => plain(StatusCode::NOT_FOUND, "not found"),
        // The primary origin re-authorizes the caller and mints a new link.
        Verdict::Expired => redirect(&origin.refresh_url(&cid)),
        Verdict::Valid => serve_blob(server, &cid).await,
    }
}

async fn serve_blob(server: &Server, cid: &CidUrl) -> AppResponse {
    let cluster = server.config.default_cluster_key();
    let jetstream = match serve_nats_jetstream(&server.config, cluster).await {
        Ok(jetstream) => jetstream,
        Err(error) => {
            // Same status the primary /v1/cid route gives this failure.
            let status = crate::finalize_err_status(StatusCode::OK, &error);
            warn!(
                "attachments: blob store unavailable: {}",
                crate::nats_access::sanitized_error_chain(&error)
            );
            return plain(status, "attachment unavailable");
        }
    };
    let resolved = match harnx_blob_store::resolve(&jetstream, cid).await {
        Ok(resolved) => resolved,
        Err(_) => {
            // The error names the CID, so log only that resolution failed.
            debug!("attachments: blob resolution failed");
            return plain(StatusCode::NOT_FOUND, "not found");
        }
    };
    let content_type = HeaderValue::from_str(&resolved.mime_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    let mut response =
        with_attachment_headers(Response::new(crate::full_body(Bytes::from(resolved.bytes))));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, content_type);
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("inline"),
    );
    response
}

fn redirect(location: &str) -> AppResponse {
    let mut response = with_attachment_headers(Response::new(crate::full_body(Bytes::new())));
    *response.status_mut() = StatusCode::SEE_OTHER;
    match HeaderValue::from_str(location) {
        Ok(value) => {
            response.headers_mut().insert(header::LOCATION, value);
            response
        }
        Err(_) => plain(StatusCode::NOT_FOUND, "not found"),
    }
}

fn plain(status: StatusCode, message: &'static str) -> AppResponse {
    let mut response = with_attachment_headers(Response::new(crate::full_body(
        Bytes::from_static(message.as_bytes()),
    )));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

fn with_attachment_headers(mut response: AppResponse) -> AppResponse {
    for (name, value) in ATTACHMENT_HEADERS {
        response
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    response
}
