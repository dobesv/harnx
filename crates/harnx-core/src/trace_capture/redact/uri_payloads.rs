//! Replacing `data:` URI payloads in text and in URLs with
//! `[omitted N bytes]`.

use std::borrow::Cow;
use std::ops::Range;

use super::super::data_uri::{contains_data_scheme, find_data_uris};
use super::super::omitted_placeholder;

/// `text` with the payload of each `data:` URI (see [`find_data_uris`])
/// replaced by `[omitted N bytes]`, borrowed when there is none. `N` counts
/// the payload as written, percent escapes and padding included.
///
/// Redacting twice changes nothing: the placeholder starts with `[`, which
/// can't start a payload, so a second pass finds every URI's payload empty,
/// and empty payloads are left alone.
pub fn redact_data_uris(text: &str) -> Cow<'_, str> {
    if !contains_data_scheme(text) {
        return Cow::Borrowed(text);
    }
    let payloads: Vec<_> = find_data_uris(text)
        .into_iter()
        .map(|uri| uri.payload)
        .collect();
    replace_payloads(text, &payloads)
}

/// [`redact_data_uris`] for a URL, such as an image reference. A query or
/// fragment value that starts with a `data:` URI is taken to be that URI
/// whole, so its payload runs to the end of the value (the next `&` or `#`)
/// over any bytes; elsewhere the usual payload boundary applies. Without
/// this, `?image=data:,one(two)three` would keep `(two)three`.
///
/// Every payload [`redact_data_uris`] replaces is replaced here too: a
/// payload that overlaps or touches an extended one is merged with it, so
/// the union is replaced and no byte of either is kept. A value whose
/// payload already starts with an `[omitted N bytes]` placeholder isn't
/// extended, so redacting twice changes nothing.
pub fn redact_url_data_uris(url: &str) -> Cow<'_, str> {
    if !contains_data_scheme(url) {
        return Cow::Borrowed(url);
    }
    let bytes = url.as_bytes();
    let query = bytes.iter().position(|&byte| matches!(byte, b'?' | b'#'));
    // The first `&` or `#` at or after the last URI that starts a value.
    // URIs come in order, so it only moves forward: the scan stays linear.
    let mut value_end = 0;
    let mut payloads: Vec<Range<usize>> = Vec::new();
    for uri in find_data_uris(url) {
        let mut payload = uri.payload;
        if starts_value(bytes, query, uri.range.start) {
            if value_end < uri.range.start {
                value_end = bytes[uri.range.start..]
                    .iter()
                    .position(|&byte| matches!(byte, b'&' | b'#'))
                    .map_or(bytes.len(), |offset| uri.range.start + offset);
            }
            // (A value can end inside the metadata, before the payload.)
            let redacted = url
                .get(payload.start..value_end)
                .is_some_and(starts_with_placeholder);
            if !redacted {
                payload.end = payload.end.max(value_end);
            }
        }
        match payloads.last_mut() {
            Some(last) if payload.start <= last.end => last.end = last.end.max(payload.end),
            _ => payloads.push(payload),
        }
    }
    replace_payloads(url, &payloads)
}

/// Whether a URI whose scheme starts at `start` starts a query or fragment
/// value: it follows a `?`, `&`, `#` or `=` at or after `query`, the first
/// `?` or `#` in the URL.
fn starts_value(bytes: &[u8], query: Option<usize>, start: usize) -> bool {
    query.is_some_and(|query| start > query)
        && matches!(bytes[start - 1], b'?' | b'&' | b'#' | b'=')
}

/// Whether `text` starts with an `[omitted N bytes]` placeholder.
fn starts_with_placeholder(text: &str) -> bool {
    text.strip_prefix("[omitted ")
        .and_then(|rest| rest.split_once(" bytes]"))
        .is_some_and(|(count, _)| {
            !count.is_empty() && count.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// `text` with each non-empty range in `payloads` (in order, without
/// overlap) replaced by `[omitted N bytes]`; borrowed when there is none.
fn replace_payloads<'a>(text: &'a str, payloads: &[Range<usize>]) -> Cow<'a, str> {
    let mut payloads = payloads
        .iter()
        .filter(|payload| !payload.is_empty())
        .peekable();
    if payloads.peek().is_none() {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for payload in payloads {
        out.push_str(&text[copied..payload.start]);
        out.push_str(&omitted_placeholder(payload.len()));
        copied = payload.end;
    }
    out.push_str(&text[copied..]);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_value_that_is_a_uri_is_replaced_to_its_end() {
        let cases = [
            (
                "https://example.test/render?image=data:,one(two)three",
                "https://example.test/render?image=data:,[omitted 13 bytes]",
            ),
            (
                "https://example.test/r?a=1&image=data:,x'y(z)&b=2#f",
                "https://example.test/r?a=1&image=data:,[omitted 6 bytes]&b=2#f",
            ),
            (
                "https://example.test/r#data:,a?b=data:,c(d)",
                "https://example.test/r#data:,[omitted 14 bytes]",
            ),
            (
                "https://example.test/r?x=data:image/png;base64,QUJD(e)",
                "https://example.test/r?x=data:image/png;base64,[omitted 7 bytes]",
            ),
            // Not at the start of a value: the usual boundary.
            (
                "https://example.test/r?q=see+data:,one(two)",
                "https://example.test/r?q=see+data:,[omitted 3 bytes](two)",
            ),
            // The value ends inside the metadata: the usual boundary.
            (
                "https://example.test/r?a=data:x&y,one(two)",
                "https://example.test/r?a=data:x&y,[omitted 3 bytes](two)",
            ),
            // A URI whose scheme starts inside an extended payload: the
            // payloads are merged, so none of its payload is kept.
            (
                "https://example.test/r#data:,one(data:,salt&pepper)",
                "https://example.test/r#data:,[omitted 21 bytes])",
            ),
            (
                "https://example.test/r#data:,one(data:x&y,secret)",
                "https://example.test/r#data:,[omitted 10 bytes]&y,[omitted 6 bytes])",
            ),
            (
                "https://example.test/r?a=data:,one(data:,b&c)&d=1",
                "https://example.test/r?a=data:,[omitted 13 bytes])&d=1",
            ),
            // Outside the query: the usual boundary.
            (
                "https://example.test/data:,one(two)?a=1",
                "https://example.test/data:,[omitted 3 bytes](two)?a=1",
            ),
        ];
        for (url, expected) in cases {
            let redacted = redact_url_data_uris(url);
            assert_eq!(redacted, expected, "{url}");
            assert_eq!(redact_url_data_uris(&redacted), redacted, "{url}");
            assert_keeps_no_redacted_byte(url, &redacted);
        }
        let plain = "https://example.test/r?a=1&b=data#x";
        assert!(matches!(redact_url_data_uris(plain), Cow::Borrowed(_)));
    }

    /// No byte [`redact_data_uris`] replaces survives in `redacted`: each
    /// of its payloads lies inside a payload `redact_url_data_uris` replaced.
    fn assert_keeps_no_redacted_byte(url: &str, redacted: &str) {
        let covered = url_payloads(url, redacted);
        for uri in find_data_uris(url) {
            if uri.payload.is_empty() {
                continue;
            }
            assert!(
                covered
                    .iter()
                    .any(|range| range.start <= uri.payload.start && uri.payload.end <= range.end),
                "{url}: {:?} kept in {redacted}",
                &url[uri.payload]
            );
        }
    }

    /// The ranges of `url` that became placeholders in `redacted`, found by
    /// walking both strings in step.
    fn url_payloads(url: &str, redacted: &str) -> Vec<Range<usize>> {
        let mut ranges = Vec::new();
        let (mut at, mut out) = (0, 0);
        while out < redacted.len() {
            let rest = &redacted[out..];
            let placeholder = rest
                .strip_prefix("[omitted ")
                .and_then(|tail| tail.split_once(" bytes]"))
                .and_then(|(count, _)| count.parse::<usize>().ok());
            match placeholder {
                Some(n) if !url[at..].starts_with("[omitted ") => {
                    ranges.push(at..at + n);
                    at += n;
                    out += omitted_placeholder(n).len();
                }
                _ => {
                    at += 1;
                    out += 1;
                }
            }
        }
        ranges
    }

    /// Many values in one URL: each byte is visited a bounded number of
    /// times, since each value is closed once and each URI matched once.
    #[test]
    fn many_query_values_are_handled_in_one_pass() {
        let url = format!("https://example.test/r?{}", "a=data:,(x)&".repeat(20_000));
        let redacted = redact_url_data_uris(&url);
        assert_eq!(redacted.matches("[omitted 3 bytes]").count(), 20_000);
        // Delimiters with no URI after them cost nothing per delimiter.
        let url = format!("https://example.test/r?{}data:,(x)", "&=#?".repeat(250_000));
        let redacted = redact_url_data_uris(&url);
        assert!(
            redacted.ends_with("data:,[omitted 3 bytes]"),
            "{}",
            &redacted[redacted.len() - 40..]
        );
    }
}
