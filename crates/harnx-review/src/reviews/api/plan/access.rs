// SPDX-License-Identifier: MIT OR Apache-2.0

//! Who may open a plan review, and the attachment links its page gets.
//!
//! Plan reviews are capability links in both modes. `reviews_link_plan` returns
//! `<base>plans/<plan>?token=<t>`, the browser sends `t` back in [`TOKEN_HEADER`] on every plan
//! API call, and attachments are served from a separate origin under a credential derived from
//! the same token ([`credential`]). The browser session still decides who the reviewer is; the
//! token decides which plan they may see.
//!
//! A missing review, a missing token and a wrong token all answer with the same 404
//! ([`NOT_FOUND`]), so a request can't tell a plan that isn't linked from one it can't open.

use crate::{
    error::{Error, Result},
    model::ReviewTarget,
    reviews::model::{PlanToken, ReviewDoc},
};
use axum::http::{HeaderMap, StatusCode};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use sha2::{Digest, Sha256};
use url::Url;

/// Header carrying the plan review token on plan API requests.
pub const TOKEN_HEADER: &str = "x-review-token";

/// Domain separator for attachment credentials, so the credential is never a value usable as
/// the token itself.
const CREDENTIAL_CONTEXT: &str = "harnx-review-attachments:";

/// The one answer for a plan review this request can't open.
pub const NOT_FOUND: Error =
    Error::new(StatusCode::NOT_FOUND, "not_found", "plan review not found");

/// The origin plan attachments are served from. `None` when attachments are disabled (OAuth
/// mode without `--attachment-base`).
#[derive(Clone, Debug, Default)]
pub struct AttachmentOrigin {
    pub base: Option<Url>,
}

/// Token checks and attachment links for plan reviews.
#[derive(Clone, Debug, Default)]
pub struct PlanAccess {
    attachments: AttachmentOrigin,
}

impl PlanAccess {
    pub fn new(attachments: AttachmentOrigin) -> Self {
        Self { attachments }
    }

    pub fn attachments_enabled(&self) -> bool {
        self.attachments.base.is_some()
    }

    /// The attachment origin as a CSP source (`scheme://host[:port]`), when enabled.
    pub fn attachment_source(&self) -> Option<String> {
        self.attachments
            .base
            .as_ref()
            .map(|base| base.origin().ascii_serialization())
    }

    /// The attachment base's path (`/` or `/<prefix>/`), when enabled.
    pub fn attachment_base_path(&self) -> Option<String> {
        self.attachments
            .base
            .as_ref()
            .map(|base| base.path().to_owned())
    }

    /// Where the page loads attachment `cid` of plan review `doc`, or `None` when attachments
    /// are disabled, the document has no token yet, or `cid` isn't a canonical media URL.
    pub fn attachment_href(&self, doc: &ReviewDoc, cid: &str) -> Option<Url> {
        let base = self.attachments.base.as_ref()?;
        let token = doc.access_token.as_ref()?;
        let ReviewTarget::Plan { plan_url } = &doc.target else {
            return None;
        };
        let media = cid.strip_prefix("cid:media:")?;
        crate::plan_source::parse_canonical(cid)?;
        let plan = super::encode_component(plan_url);
        Url::parse(&format!(
            "{base}plans/{plan}/{}/media/{media}",
            credential(token)
        ))
        .ok()
    }
}

/// The request may read `doc`: it carries the document's token.
pub fn read(doc: &ReviewDoc, token: Option<&str>) -> Result<()> {
    match (&doc.access_token, token) {
        (Some(expected), Some(actual)) if crate::auth::constant_eq(actual, expected.expose()) => {
            Ok(())
        }
        _ => Err(NOT_FOUND),
    }
}

/// [`read`], and the mutation names the generation the token belongs to. A token is
/// never valid for another generation, so a mismatch is the same 404.
pub fn write(doc: &ReviewDoc, token: Option<&str>, generation: &str) -> Result<()> {
    read(doc, token)?;
    if doc.generation != generation {
        return Err(NOT_FOUND);
    }
    Ok(())
}

/// The attachment request's credential belongs to `doc`'s current token.
pub fn attachment(doc: &ReviewDoc, presented: &str) -> Result<()> {
    match &doc.access_token {
        Some(token) if crate::auth::constant_eq(presented, &credential(token)) => Ok(()),
        _ => Err(NOT_FOUND),
    }
}

/// `base64url(sha256("harnx-review-attachments:" || token))`, the path credential of a plan's
/// attachment URLs. It changes with the token, so a new generation invalidates old links.
pub fn credential(token: &PlanToken) -> String {
    let mut hasher = Sha256::new();
    hasher.update(CREDENTIAL_CONTEXT.as_bytes());
    hasher.update(token.expose().as_bytes());
    URL_SAFE_NO_PAD.encode(hasher.finalize())
}

/// The plan review token a request carries, if any.
pub fn token(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(TOKEN_HEADER).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    value.to_str().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAN: &str = "cid:plan:pantheon%2Fdaedalus/ayLHiQ/plan";
    const MEDIA: &str =
        "cid:media:pantheon%2Fdaedalus/ayLHiQ/4defd9ccc6879ac2e15a25b1347fe225a4504699f40bc0dbb2fc7878faf82a93";

    fn doc(token: Option<&str>) -> ReviewDoc {
        let mut doc = crate::reviews::model::test_support::doc();
        doc.repository = None;
        doc.target = ReviewTarget::Plan {
            plan_url: PLAN.into(),
        };
        doc.access_token = token.map(|token| PlanToken::new(token.into()));
        doc
    }

    fn access(base: Option<&str>) -> PlanAccess {
        PlanAccess::new(AttachmentOrigin {
            base: base.map(|base| base.parse().unwrap()),
        })
    }

    #[test]
    fn only_the_documents_token_opens_it() {
        assert!(read(&doc(Some("t")), Some("t")).is_ok());
        for (stored, presented) in [(Some("t"), Some("u")), (Some("t"), None), (None, Some("t"))] {
            let error = read(&doc(stored), presented).unwrap_err();
            assert_eq!(
                (error.status, error.code),
                (StatusCode::NOT_FOUND, "not_found")
            );
        }
        assert!(write(&doc(Some("t")), Some("t"), "g").is_ok());
        assert_eq!(
            write(&doc(Some("t")), Some("t"), "other").unwrap_err().code,
            "not_found"
        );
    }

    #[test]
    fn attachment_links_carry_a_credential_derived_from_the_token() {
        let access = access(Some("https://files.example/review/"));
        let doc = doc(Some("t"));
        let href = access.attachment_href(&doc, MEDIA).unwrap();
        let cred = credential(doc.access_token.as_ref().unwrap());
        assert_eq!(
            href.as_str(),
            format!(
                "https://files.example/review/plans/cid%3Aplan%3Apantheon%252Fdaedalus%2FayLHiQ%2Fplan/{cred}/media/pantheon%2Fdaedalus/ayLHiQ/4defd9ccc6879ac2e15a25b1347fe225a4504699f40bc0dbb2fc7878faf82a93"
            )
        );
        assert!(!href.as_str().contains("=t"));
        assert!(attachment(&doc, &cred).is_ok());
        assert!(attachment(&doc, "t").is_err());
        let rotated = super::tests::doc(Some("t2"));
        assert!(attachment(&rotated, &cred).is_err());
        assert_eq!(
            access.attachment_source().as_deref(),
            Some("https://files.example")
        );
        assert!(self::access(None).attachment_href(&doc, MEDIA).is_none());
        assert!(access.attachment_href(&doc, "cid:plan:a/b/c").is_none());
    }

    #[test]
    fn a_repeated_token_header_is_no_token() {
        let mut headers = HeaderMap::new();
        headers.append(TOKEN_HEADER, "a".parse().unwrap());
        assert_eq!(token(&headers), Some("a"));
        headers.append(TOKEN_HEADER, "a".parse().unwrap());
        assert_eq!(token(&headers), None);
    }
}
