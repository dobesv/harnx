// SPDX-License-Identifier: MIT OR Apache-2.0

//! The attachment listener: plan attachments served from their own origin.
//!
//! Attachments are agent-written HTML and images, so they never share an origin with the review
//! UI or its session cookie. A URL is
//! `<attachment base>plans/<encodeURIComponent(plan)>/<credential>/media/<agent>/<session>/<hash>`,
//! where the credential comes from the plan review's token ([`super::access::credential`]), so
//! the link works without a session, cookie or `Origin` check and stops working when the review
//! gets a new generation. Relative links inside an HTML attachment resolve to sibling
//! attachments under the same prefix, and those are served too when the plan links them.
//!
//! Outcomes, in order: the same 404 for anything this request can't see (malformed path, unknown
//! or unlinked plan, wrong or stale credential, non-media or unreferenced URL, missing object),
//! then 503 when a store can't be read, 413 for an oversized object, 415 for a type without a
//! preview, and 200. Only `GET` and `HEAD` are served; other methods on an attachment URL get
//! 405. `<attachment base>healthz` answers `ok` for health checks.

use super::access::NOT_FOUND;
use crate::{
    error::{Error, Result},
    listener::{Bounds, HostCheck},
    model::ReviewTarget,
    plan_source::{PlanSource, PlanUrl},
    reviews::ReviewStore,
};
use axum::{
    extract::{Request, State},
    http::{header, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    Router,
};
use harnx_core::cid_url::CidUrl;
use percent_encoding::percent_decode_str;
use std::sync::Arc;

/// What the attachment listener reads.
#[derive(Clone)]
pub struct AttachmentState {
    pub store: Arc<ReviewStore>,
    pub plans: Arc<dyn PlanSource>,
    /// Path of the attachment base (`/` or `/<prefix>/`): every attachment URL starts with it.
    pub base_path: String,
}

/// The attachment listener's router: bounds (its own limits, not the review listener's) and the
/// attachment headers outside everything, then the local `Host` check when there is one.
pub fn router(state: AttachmentState, bounds: &Bounds, host: Option<HostCheck>) -> Router {
    // `<base path>healthz`, like the review listener's, so ingress can health-check this
    // upstream on its own. It can't collide with an attachment URL, which needs `plans/`.
    let health = format!("{}healthz", state.base_path);
    let mut app = Router::new()
        .route(&health, axum::routing::get(|| async { "ok\n" }))
        .fallback(serve)
        .with_state(state);
    if let Some(host) = host {
        app = app.layer(middleware::from_fn_with_state(host, check_host));
    }
    bounds.wrap_with(app, crate::listener::attachment_headers)
}

async fn check_host(State(host): State<HostCheck>, request: Request, next: Next) -> Response {
    match host.check(request.headers()) {
        Ok(()) => next.run(request).await,
        Err(error) => error.into_response(),
    }
}

/// One attachment URL, split from the raw (still percent-encoded) request path.
#[derive(Debug, PartialEq, Eq)]
struct AttachmentPath {
    plan: String,
    credential: String,
    media: String,
}

/// Splits `<base_path>plans/<plan>/<credential>/media/<agent>/<session>/<hash>`. The plan
/// segment is decoded once (it was encoded with `encodeURIComponent`); the media segments stay
/// as sent, so the agent's `%2F` survives into the canonical `cid:media:` URL.
fn split(base_path: &str, raw: &str) -> Option<AttachmentPath> {
    let rest = raw.strip_prefix(base_path)?.strip_prefix("plans/")?;
    let segments: Vec<&str> = rest.split('/').collect();
    let [plan, credential, "media", agent, session, hash] = segments.as_slice() else {
        return None;
    };
    if [*plan, *credential, *agent, *session, *hash]
        .iter()
        .any(|segment| segment.is_empty())
    {
        return None;
    }
    Some(AttachmentPath {
        plan: percent_decode_str(plan).decode_utf8().ok()?.into_owned(),
        credential: (*credential).to_owned(),
        media: format!("cid:media:{agent}/{session}/{hash}"),
    })
}

async fn serve(State(state): State<AttachmentState>, request: Request) -> Response {
    let Some(path) = split(&state.base_path, request.uri().path()) else {
        return NOT_FOUND.into_response();
    };
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        let mut response = Error::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_allowed",
            "attachments are read with GET",
        )
        .into_response();
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return response;
    }
    attachment(&state, &path)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}

async fn attachment(state: &AttachmentState, path: &AttachmentPath) -> Result<Response> {
    let plan = PlanUrl::parse(&path.plan).map_err(|_| NOT_FOUND)?;
    let media = crate::plan_source::parse_canonical(&path.media)
        .filter(|url| matches!(url, CidUrl::Media { .. }))
        .ok_or(NOT_FOUND)?;
    let target = ReviewTarget::Plan {
        plan_url: plan.to_string(),
    };
    let review = state.store.read(&target).await?.ok_or(NOT_FOUND)?;
    super::access::attachment(&review.review, &path.credential)?;
    super::view::serve_attachment(state.plans.as_ref(), &plan, &media).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_paths_keep_the_agent_escape() {
        let raw = "/files/plans/cid%3Aplan%3Apantheon%252Fdaedalus%2FayLHiQ%2Fp/cred/media/pantheon%2Fdaedalus/ayLHiQ/abc";
        assert_eq!(
            split("/files/", raw),
            Some(AttachmentPath {
                plan: "cid:plan:pantheon%2Fdaedalus/ayLHiQ/p".into(),
                credential: "cred".into(),
                media: "cid:media:pantheon%2Fdaedalus/ayLHiQ/abc".into(),
            })
        );
        assert_eq!(split("/", raw), None);
        for bad in [
            "/plans/p/cred/media/a/s",
            "/plans/p/cred/media/a/s/h/x",
            "/plans/p/cred/plan/a/s/h",
            "/plans/p//media/a/s/h",
            "/api/plans/p/cred/media/a/s/h",
        ] {
            assert_eq!(split("/", bad), None, "{bad}");
        }
    }
}
