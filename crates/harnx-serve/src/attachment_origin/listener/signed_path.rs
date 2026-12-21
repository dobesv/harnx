// SPDX-License-Identifier: MIT OR Apache-2.0

//! Request checks for the attachment listener: the signed path and the
//! request's hostname.

use harnx_core::cid_url::CidUrl;
use http::header;

use super::super::AttachmentOrigin;

/// Split `<exp>/<sig>/<encoded-cid>`.
pub(super) fn parse_signed_path(rest: &str) -> Option<(u64, &str, CidUrl)> {
    let mut parts = rest.splitn(SIGNED_PATH_SEGMENTS, '/');
    let exp = parse_exp(parts.next()?)?;
    let sig = parts.next().filter(|sig| !sig.is_empty())?;
    let cid = decode_cid(parts.next()?)?;
    Some((exp, sig, cid))
}

/// `<exp>`, `<sig>` and the encoded CID.
const SIGNED_PATH_SEGMENTS: usize = 3;

/// `exp` must be decimal digits with no sign or leading zero, the way it was
/// signed, so one expiry has exactly one spelling.
fn parse_exp(text: &str) -> Option<u64> {
    text.parse::<u64>()
        .ok()
        .filter(|exp| exp.to_string() == text)
}

fn decode_cid(encoded: &str) -> Option<CidUrl> {
    let decoded = percent_encoding::percent_decode_str(encoded)
        .decode_utf8()
        .ok()?;
    CidUrl::parse(&decoded).ok()
}

/// The request's hostname must be the base's, case-insensitive and ignoring
/// the port, so a rebound DNS name can't reach the listener. The URI
/// authority (HTTP/2 `:authority`, absolute-form) and the `Host` header must
/// agree when both are present. A missing or unparsable authority, more than
/// one `Host` header, or userinfo (`@`) in either one fails.
pub(crate) fn host_matches<B>(req: &hyper::Request<B>, origin: &AttachmentOrigin) -> bool {
    let Some(expected) = origin.base().host_str() else {
        return false;
    };
    let uri_host = match req.uri().authority() {
        Some(authority) if authority.as_str().contains('@') => return false,
        Some(authority) => Some(authority.host()),
        None => None,
    };
    let mut hosts = req.headers().get_all(header::HOST).iter();
    let header_host = match (hosts.next(), hosts.next()) {
        (None, _) => None,
        (Some(value), None) => match header_authority(value) {
            Some(authority) => Some(authority),
            None => return false,
        },
        (Some(_), Some(_)) => return false,
    };
    let host = match (uri_host, header_host.as_ref().map(|a| a.host())) {
        (Some(uri), Some(header)) if !uri.eq_ignore_ascii_case(header) => return false,
        (Some(uri), _) => uri,
        (None, Some(header)) => header,
        (None, None) => return false,
    };
    host.eq_ignore_ascii_case(expected)
}

/// Parse a `Host` header as an authority with no userinfo.
fn header_authority(value: &http::HeaderValue) -> Option<http::uri::Authority> {
    let text = value.to_str().ok().filter(|text| !text.contains('@'))?;
    text.parse().ok()
}
