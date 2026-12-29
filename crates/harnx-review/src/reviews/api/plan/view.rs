// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reading a plan review: the plan's items, linked attachments (with the links the attachment
//! listener serves them under) and stale comments. Also the serving decisions the attachment
//! listener ([`super::attachment`]) shares with this listing.

use super::{linked, plan_page_url, PlanReviewState, PLAN_ATTACHMENT_BYTES};
use crate::{
    auth::VerifiedBrowser,
    error::{Error, Result},
    plan_source::{AttachmentBytes, PlanContent, PlanSource, PlanSourceError},
    reviews::model::ReviewVersion,
};
use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use harnx_core::cid_url::CidUrl;
use serde::Serialize;
use std::collections::BTreeMap;

/// CSP for raster image previews: `harnx-serve`'s `CID_CONTENT_SECURITY_POLICY` without
/// `frame-ancestors 'self'`. The page shows images with `<img>`, never in a frame.
const IMAGE_PREVIEW_CSP: &str =
    "default-src 'none'; img-src 'self'; style-src 'unsafe-inline'; sandbox";

/// CSP for HTML attachments opened in their own tab. Scripts may run (mockups are often
/// interactive) inside an opaque-origin sandbox on the attachment origin, so they can't read
/// cookies or storage of any origin and can't be framed.
const HTML_ATTACHMENT_CSP: &str =
    "sandbox allow-scripts allow-popups allow-forms; frame-ancestors 'none'";

/// Every attachment request the attachment listener can't serve for lack of access or of the
/// object itself: the same 404 as an unknown plan review.
const ATTACHMENT_MISSING: Error = super::access::NOT_FOUND;
const ATTACHMENT_UNAVAILABLE: Error = Error::new(
    StatusCode::SERVICE_UNAVAILABLE,
    "attachment_unavailable",
    "attachment can't be read right now; retry shortly",
);
const ATTACHMENT_TOO_LARGE: Error = Error::limit("attachment exceeds the 8 MiB preview limit");
const PLAN_TOO_LARGE: &str = "plan review exceeds the 8 MiB response limit; reduce the plan's \
     total content or move some items into a separate plan";
const NO_PREVIEW: Error = Error::new(
    StatusCode::UNSUPPORTED_MEDIA_TYPE,
    "attachment_no_preview",
    "attachment type has no preview",
);

/// How the page may show an attachment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewKind {
    /// Original HTML opened in a new tab from the attachment origin.
    Html,
    /// `<img>` from the attachment origin (raster allowlist, no SVG).
    Image,
    /// Metadata only.
    None,
}

fn preview_kind(mime_type: &str) -> PreviewKind {
    let base = mime_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "text/html" => PreviewKind::Html,
        "image/jpeg" | "image/png" | "image/gif" | "image/webp" => PreviewKind::Image,
        _ => PreviewKind::None,
    }
}

#[derive(Serialize)]
struct PlanItemView<'a> {
    url: &'a str,
    kind: crate::plan_source::PlanItemKind,
    title: &'a str,
    /// Stored record (front matter and Markdown body); comment line numbers are 1-based over it.
    content: &'a str,
    revision: u64,
}

#[derive(Serialize)]
struct AttachmentView<'a> {
    url: &'a str,
    mime_type: Option<&'a str>,
    size: Option<u64>,
    referenced_by: &'a [String],
    preview: PreviewKind,
    /// Whether the attachment listener serves this attachment's bytes.
    eligible: bool,
    /// Why the bytes are refused: `missing`, `unavailable` (lookup failed; retry), `too_large`
    /// or `no_preview`.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    /// Where the page loads an eligible attachment from. `None` when it isn't eligible or
    /// attachments are disabled on this server.
    href: Option<String>,
}

/// A comment whose anchor no longer matches the plan's current content.
#[derive(Serialize)]
struct StaleComment {
    /// The item's current revision, or `None` when the item or attachment is gone from the plan.
    current_revision: Option<u64>,
}

#[derive(Serialize)]
struct PlanReviewView<'a> {
    plan_url: &'a str,
    /// Version of the plan text in `items`; see [`PlanContent::version`].
    plan_version: String,
    page_url: String,
    max_attachment_bytes: u64,
    /// Whether this server serves attachments at all (OAuth mode needs `--attachment-base`).
    attachments_enabled: bool,
    review: &'a ReviewVersion,
    items: Vec<PlanItemView<'a>>,
    attachments: Vec<AttachmentView<'a>>,
    stale_comments: BTreeMap<&'a str, StaleComment>,
}

/// `info` as listed, with `href` kept only for an eligible attachment.
fn attachment_view(
    info: &crate::plan_source::AttachmentInfo,
    href: Option<url::Url>,
) -> AttachmentView<'_> {
    let preview = info
        .mime_type
        .as_deref()
        .map_or(PreviewKind::None, preview_kind);
    let reason = match info.size {
        None if info.unavailable => Some("unavailable"),
        None => Some("missing"),
        Some(size) if size > PLAN_ATTACHMENT_BYTES => Some("too_large"),
        Some(_) if preview == PreviewKind::None => Some("no_preview"),
        Some(_) => None,
    };
    AttachmentView {
        url: &info.url,
        mime_type: info.mime_type.as_deref(),
        size: info.size,
        referenced_by: &info.referenced_by,
        preview,
        eligible: reason.is_none(),
        reason,
        href: href.filter(|_| reason.is_none()).map(String::from),
    }
}

fn stale_comments<'a>(
    review: &'a ReviewVersion,
    content: &PlanContent,
) -> BTreeMap<&'a str, StaleComment> {
    let mut stale = BTreeMap::new();
    for comment in &review.review.comments {
        let Some(anchor) = comment.anchor.plan() else {
            continue;
        };
        if anchor.item_url.starts_with("cid:media:") {
            if !content.attachments.iter().any(|a| a.url == anchor.item_url) {
                stale.insert(
                    comment.id.as_str(),
                    StaleComment {
                        current_revision: None,
                    },
                );
            }
            continue;
        }
        let current = content
            .items
            .iter()
            .find(|item| item.url == anchor.item_url)
            .map(|item| item.revision);
        if current != anchor.revision || current.is_none() {
            stale.insert(
                comment.id.as_str(),
                StaleComment {
                    current_revision: current,
                },
            );
        }
    }
    stale
}

pub(super) async fn read(
    _browser: VerifiedBrowser,
    State(api): State<PlanReviewState>,
    Path(plan): Path<String>,
    headers: HeaderMap,
) -> Result<Response> {
    let (plan, _, review) = linked(&api, &plan, &headers).await?;
    let content = api.plans.load(&plan).await?;
    let attachments = content
        .attachments
        .iter()
        .map(|info| attachment_view(info, api.access.attachment_href(&review.review, &info.url)))
        .collect();
    let review = review.rebased(&api.service.cache.config().public_base);
    let view = PlanReviewView {
        plan_url: &content.plan_url,
        plan_version: content.version(),
        page_url: plan_page_url(&api.service.cache.config().public_base, &plan),
        max_attachment_bytes: PLAN_ATTACHMENT_BYTES,
        attachments_enabled: api.access.attachments_enabled(),
        review: &review,
        items: content
            .items
            .iter()
            .map(|item| PlanItemView {
                url: &item.url,
                kind: item.kind,
                title: &item.title,
                content: &item.content,
                revision: item.revision,
            })
            .collect(),
        attachments,
        stale_comments: stale_comments(&review, &content),
    };
    view_response(&view)
}

fn view_response(view: &PlanReviewView<'_>) -> Result<Response> {
    crate::http::bounded_json_or(view, PLAN_TOO_LARGE)
}

/// The CSP an eligible attachment is served with, or why it is refused.
fn preview_csp(view: &AttachmentView<'_>) -> Result<&'static str> {
    match (view.reason, view.preview) {
        (None, PreviewKind::Html) => Ok(HTML_ATTACHMENT_CSP),
        (None, PreviewKind::Image) => Ok(IMAGE_PREVIEW_CSP),
        (Some("missing"), _) => Err(ATTACHMENT_MISSING),
        (Some("unavailable"), _) => Err(ATTACHMENT_UNAVAILABLE),
        (Some("too_large"), _) => Err(ATTACHMENT_TOO_LARGE),
        _ => Err(NO_PREVIEW),
    }
}

async fn attachment_bytes(plans: &dyn PlanSource, url: &CidUrl) -> Result<AttachmentBytes> {
    plans
        .attachment(url, PLAN_ATTACHMENT_BYTES)
        .await
        .map_err(read_refusal)
}

/// The preview error for a failed byte read of an attachment the listing allowed.
fn read_refusal(error: PlanSourceError) -> Error {
    match error {
        PlanSourceError::TooLarge { .. } => ATTACHMENT_TOO_LARGE,
        // Listed a moment ago, gone now.
        PlanSourceError::NotFound(_) => ATTACHMENT_MISSING,
        PlanSourceError::Read(error) => {
            eprintln!("harnx-review: attachment read failed: {error:#}");
            ATTACHMENT_UNAVAILABLE
        }
        // The listing already accepted this URL, so a refusal here is a bug worth naming.
        PlanSourceError::InvalidUrl
        | PlanSourceError::InvalidPaths(_)
        | PlanSourceError::InvalidFile { .. }
        | PlanSourceError::FilesTooLarge { .. } => {
            eprintln!("harnx-review: attachment read refused a listed URL as invalid");
            ATTACHMENT_UNAVAILABLE
        }
        PlanSourceError::Unavailable => ATTACHMENT_UNAVAILABLE,
    }
}

/// Serves linked attachment `url` of `plan`: the listing decides (missing, unavailable, too
/// large, no preview) before any bytes are read, and types the response.
pub(super) async fn serve_attachment(
    plans: &dyn PlanSource,
    plan: &crate::plan_source::PlanUrl,
    url: &CidUrl,
) -> Result<Response> {
    let info = plans
        .linked_attachment(plan, url)
        .await
        .map_err(lookup_refusal)?
        .ok_or(ATTACHMENT_MISSING)?;
    let csp = preview_csp(&attachment_view(&info, None))?;
    let bytes = attachment_bytes(plans, url).await?;
    // Type the response from the listing the decision above used, not a later read. An
    // eligible attachment always has a listed type.
    let mime = info.mime_type.as_deref().ok_or(NO_PREVIEW)?;
    preview_response(mime, csp, bytes.bytes)
}

/// A failed plan read while looking an attachment up: a missing plan is the uniform 404.
fn lookup_refusal(error: PlanSourceError) -> Error {
    match error {
        PlanSourceError::NotFound(_) | PlanSourceError::InvalidUrl => ATTACHMENT_MISSING,
        other => other.into(),
    }
}

/// Inline attachment bytes under `csp`.
fn preview_response(mime: &str, csp: &'static str, bytes: Vec<u8>) -> Result<Response> {
    let mut response = (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_str(mime).map_err(|_| Error::internal())?,
            ),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::from_static("inline"),
            ),
        ],
        bytes,
    )
        .into_response();
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(csp),
    );
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_follow_the_cid_allowlist() {
        assert_eq!(preview_kind("text/html; charset=utf-8"), PreviewKind::Html);
        assert_eq!(preview_kind("IMAGE/PNG"), PreviewKind::Image);
        assert_eq!(preview_kind("image/svg+xml"), PreviewKind::None);
        assert_eq!(preview_kind("application/pdf"), PreviewKind::None);
    }

    fn info(size: Option<u64>, unavailable: bool) -> crate::plan_source::AttachmentInfo {
        crate::plan_source::AttachmentInfo {
            url: "cid:media:a/b/c".into(),
            mime_type: size.map(|_| "image/png".into()),
            size,
            referenced_by: Vec::new(),
            unavailable,
        }
    }

    #[test]
    fn missing_and_unreadable_attachments_are_refused_differently() {
        let refusal = |info| preview_csp(&attachment_view(&info, None)).unwrap_err();
        let missing = refusal(info(None, false));
        assert_eq!(
            (missing.status, missing.code),
            (StatusCode::NOT_FOUND, "not_found")
        );
        let unavailable = refusal(info(None, true));
        assert_eq!(
            (unavailable.status, unavailable.code),
            (StatusCode::SERVICE_UNAVAILABLE, "attachment_unavailable")
        );
        let href: url::Url = "https://files.example/x".parse().unwrap();
        let unreadable = info(None, true);
        let unavailable = attachment_view(&unreadable, Some(href.clone()));
        assert_eq!(unavailable.reason, Some("unavailable"));
        assert_eq!(unavailable.href, None);
        assert_eq!(
            attachment_view(&info(Some(1), false), Some(href.clone())).href,
            Some(href.to_string())
        );
        assert_eq!(
            preview_csp(&attachment_view(&info(Some(1), false), None)).unwrap(),
            IMAGE_PREVIEW_CSP
        );
        let html_info = crate::plan_source::AttachmentInfo {
            mime_type: Some("text/html; charset=utf-8".into()),
            ..info(Some(10), false)
        };
        assert_eq!(
            preview_csp(&attachment_view(&html_info, None)).unwrap(),
            HTML_ATTACHMENT_CSP
        );

        let html_resp =
            preview_response("text/html", HTML_ATTACHMENT_CSP, b"<h1>hi</h1>".to_vec()).unwrap();
        assert_eq!(
            html_resp.headers()[header::CONTENT_SECURITY_POLICY],
            "sandbox allow-scripts allow-popups allow-forms; frame-ancestors 'none'"
        );
        let img_resp = preview_response("image/png", IMAGE_PREVIEW_CSP, vec![1, 2, 3]).unwrap();
        assert_eq!(
            img_resp.headers()[header::CONTENT_SECURITY_POLICY],
            "default-src 'none'; img-src 'self'; style-src 'unsafe-inline'; sandbox"
        );
    }

    #[test]
    fn failed_byte_reads_keep_their_meaning() {
        let refusal = |error| {
            let error = read_refusal(error);
            (error.status, error.code)
        };
        assert_eq!(
            refusal(PlanSourceError::NotFound("cid:media:a/b/c".into())),
            (StatusCode::NOT_FOUND, "not_found")
        );
        assert_eq!(
            refusal(PlanSourceError::TooLarge { size: 9, max: 8 }),
            (StatusCode::PAYLOAD_TOO_LARGE, "resource_limit")
        );
        // Store failures are the attachment's, not the plan's: 503 `attachment_unavailable`.
        let unavailable = (StatusCode::SERVICE_UNAVAILABLE, "attachment_unavailable");
        assert_eq!(refusal(PlanSourceError::Unavailable), unavailable);
        assert_eq!(
            refusal(PlanSourceError::Read(anyhow::anyhow!(
                "object store hiccup"
            ))),
            unavailable
        );
    }

    #[test]
    fn an_oversized_plan_view_is_refused_with_the_plan_message() {
        let mut doc = crate::reviews::model::test_support::doc();
        doc.repository = None;
        let review = ReviewVersion {
            revision: 1,
            review: doc,
        };
        let content = "x".repeat(crate::policy::HTTP_RESPONSE_BYTES);
        let view = PlanReviewView {
            plan_url: "cid:plan:a/b/c",
            plan_version: String::new(),
            page_url: String::new(),
            max_attachment_bytes: PLAN_ATTACHMENT_BYTES,
            attachments_enabled: false,
            review: &review,
            items: vec![PlanItemView {
                url: "cid:plan:a/b/c",
                kind: crate::plan_source::PlanItemKind::Index,
                title: "",
                content: &content,
                revision: 1,
            }],
            attachments: Vec::new(),
            stale_comments: BTreeMap::new(),
        };
        let error = view_response(&view).unwrap_err();
        assert_eq!(error.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(
            (error.code, error.message),
            ("resource_limit", PLAN_TOO_LARGE)
        );

        let small = PlanReviewView {
            items: Vec::new(),
            ..view
        };
        assert_eq!(view_response(&small).unwrap().status(), StatusCode::OK);
    }
}
