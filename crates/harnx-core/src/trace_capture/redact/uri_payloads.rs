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
/// this, `?image=data:,one(two)three` would keep `(two)three`. The payload
/// only ever grows, so nothing [`redact_data_uris`] replaces is kept.
pub fn redact_url_data_uris(url: &str) -> Cow<'_, str> {
    if !contains_data_scheme(url) {
        return Cow::Borrowed(url);
    }
    let values = query_values(url);
    let mut values = values.iter().peekable();
    let mut payloads: Vec<Range<usize>> = Vec::new();
    for uri in find_data_uris(url) {
        if payloads
            .last()
            .is_some_and(|last| uri.range.start < last.end)
        {
            continue; // inside a payload already run to the end of its value
        }
        while values
            .next_if(|value| value.start < uri.range.start)
            .is_some()
        {}
        let mut payload = uri.payload;
        if let Some(value) = values.next_if(|value| value.start == uri.range.start) {
            // A value already redacted is left alone, so redacting twice
            // changes nothing.
            // (A value can end inside the metadata, before the payload.)
            if !url
                .get(payload.start..value.end)
                .is_some_and(is_placeholder)
            {
                payload.end = payload.end.max(value.end);
            }
        }
        payloads.push(payload);
    }
    replace_payloads(url, &payloads)
}

/// The query and fragment values of `url`, in order: each run that starts
/// after a `?`, `&`, `#` or `=` at or after the first `?` or `#`, and ends at
/// the next `&` or `#`. Runs after an `=` overlap the run of their segment.
fn query_values(url: &str) -> Vec<Range<usize>> {
    let bytes = url.as_bytes();
    let Some(query) = bytes.iter().position(|&byte| matches!(byte, b'?' | b'#')) else {
        return Vec::new();
    };
    let mut values = Vec::new();
    let mut open = values.len();
    for (index, &byte) in bytes.iter().enumerate().skip(query) {
        if matches!(byte, b'&' | b'#') {
            values[open..]
                .iter_mut()
                .for_each(|value: &mut Range<usize>| value.end = index);
            open = values.len();
        }
        if matches!(byte, b'?' | b'&' | b'#' | b'=') {
            values.push(index + 1..bytes.len());
        }
    }
    values
}

/// Whether `text` is exactly an `[omitted N bytes]` placeholder.
fn is_placeholder(text: &str) -> bool {
    text.strip_prefix("[omitted ")
        .and_then(|rest| rest.strip_suffix(" bytes]"))
        .is_some_and(|count| !count.is_empty() && count.bytes().all(|byte| byte.is_ascii_digit()))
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
        }
        let plain = "https://example.test/r?a=1&b=data#x";
        assert!(matches!(redact_url_data_uris(plain), Cow::Borrowed(_)));
    }

    /// Many values in one URL: each byte is visited a bounded number of
    /// times, since each value is closed once and each URI matched once.
    #[test]
    fn many_query_values_are_handled_in_one_pass() {
        let url = format!("https://example.test/r?{}", "a=data:,(x)&".repeat(20_000));
        let redacted = redact_url_data_uris(&url);
        assert_eq!(redacted.matches("[omitted 3 bytes]").count(), 20_000);
    }
}
