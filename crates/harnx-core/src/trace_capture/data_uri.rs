//! Finding `data:` URIs inside arbitrary text.
//!
//! A URI here is the scheme `data:` (in any case), its metadata up to the
//! first literal `,`, and the payload after that comma. Any metadata counts,
//! whether or not it declares `;base64`, and any byte may appear in it
//! (quotes, apostrophes, backslashes, `<`, `>`) except two kinds:
//!
//! - Whitespace and control bytes. A URI can't contain them raw (RFC 3986),
//!   and stopping there keeps prose such as `metadata: a, b` from reading as
//!   a URI whose payload is `b`. A URI written with raw whitespace before its
//!   comma is not found; that is a known gap.
//! - The start of another `data:` scheme, which begins a new candidate.
//!
//! Nothing is percent-decoded: `%2C` in the metadata is metadata text, and a
//! percent-encoded URI (`data%3A...`, as it appears inside another URL's
//! query) is not found at all. That is a known gap too.
//!
//! Callers scan string values, never serialized JSON: once quotes don't end
//! the metadata, a scan of JSON text could run from a `data:` inside one
//! string across the quotes into the next.
//!
//! The payload is the run of URI bytes after the comma. Its alphabet
//! depends on the metadata:
//!
//! - `;base64`: base64 and base64url symbols, `=` and `%`, so padding
//!   anywhere in the run and percent escapes stay inside it.
//! - Anything else: those plus the other bytes RFC 3986 allows unescaped
//!   that don't commonly wrap a URI in prose: `.`, `~`, `!`, `$`, `&`, `*`,
//!   `,`, `;`, `:`, `?`, `#`, `@`. Quotes, parentheses and brackets end it
//!   (a placeholder starts with `[`, so a redacted URI isn't found twice).
//!   Trailing `.`, `,`, `;`, `:`, `!` and `?` are left out, as sentence
//!   punctuation after the URI.
//!
//! Any other byte ends the payload. In `data:text/plain,hello world` only
//! `hello` is the payload; ` world` stays. Base64 wrapped across lines is
//! cut at the first line break the same way.
//!
//! The alphabet includes the letters of `data`, so a payload can run into
//! another scheme. A base64 payload ends at any scheme. A text payload ends
//! only at one that starts a URI (its metadata reaches a comma); otherwise
//! the scheme's bytes are payload text, so `data:,leftdata:sample` is one
//! URI whose payload is `leftdata:sample`.
//!
//! A string that is one URI, apart from whitespace around it (it starts
//! with the scheme and holds no whitespace or control byte), has no prose
//! around it to leave alone, so a text payload there runs over every byte
//! up to the trailing whitespace or the next URI, punctuation included: in
//! `data:text/plain,one(two)three` all of `one(two)three` is the payload.
//!
//! The scan is linear in the text: every candidate that fails is abandoned
//! at the byte where it failed, and the search resumes there. Checking
//! whether a scheme inside a text payload starts a URI stops at the next
//! scheme, so these checks examine each byte at most once between them, and
//! the whole scan examines each byte a bounded number of times.

use std::ops::Range;

/// One `data:` URI found in a text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataUriMatch {
    /// The whole URI, from the scheme through the end of the payload.
    pub range: Range<usize>,
    /// The payload. May be empty.
    pub payload: Range<usize>,
    /// Whether the metadata's last parameter is `base64`.
    pub base64: bool,
    /// The media type before the first `;`, if it is a plain MIME token of
    /// at most [`MAX_MIME_LEN`] bytes; [`UNKNOWN_MIME`] if it is anything
    /// else, since it is untrusted text shown in placeholders. Empty when
    /// the URI names none.
    pub mime_type: String,
}

/// The scheme, matched in any case.
const SCHEME: &[u8] = b"data:";
/// The longest media type reported as written.
pub const MAX_MIME_LEN: usize = 64;
/// Reported in place of a media type that is too long or not a MIME token.
pub const UNKNOWN_MIME: &str = "application/octet-stream";

/// Every `data:` URI in `text`, in order and without overlap.
pub fn find_data_uris(text: &str) -> Vec<DataUriMatch> {
    let bytes = text.as_bytes();
    let standalone = is_standalone(bytes);
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(start) = next_scheme(bytes, at) {
        match parse_after_scheme(bytes, start, standalone) {
            Ok(uri) => {
                at = uri.range.end;
                found.push(uri);
            }
            // Resume where the candidate failed; nothing before that byte
            // starts another URI.
            Err(stopped_at) => at = stopped_at,
        }
    }
    found
}

/// Whether `text` contains a `data:` scheme anywhere.
pub fn contains_data_scheme(text: &str) -> bool {
    next_scheme(text.as_bytes(), 0).is_some()
}

/// The first position at or after `from` where the scheme begins.
fn next_scheme(bytes: &[u8], from: usize) -> Option<usize> {
    (from..bytes.len()).find(|&index| {
        count_step();
        is_scheme_at(bytes, index)
    })
}

#[cfg(test)]
thread_local! {
    /// Bytes examined by the scan on this thread, for the linearity test.
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One byte examined by the scan. Each step does constant work.
fn count_step() {
    #[cfg(test)]
    STEPS.with(|steps| steps.set(steps.get() + 1));
}

fn is_scheme_at(bytes: &[u8], index: usize) -> bool {
    bytes
        .get(index..index + SCHEME.len())
        .is_some_and(|candidate| candidate.eq_ignore_ascii_case(SCHEME))
}

/// The URI whose scheme starts at `start`, or the position at which it
/// stopped being one: whitespace, a control byte or another scheme before
/// the comma, or no comma at all. A failed candidate always stops after
/// `start`.
fn parse_after_scheme(bytes: &[u8], start: usize, standalone: bool) -> Result<DataUriMatch, usize> {
    let meta_start = start + SCHEME.len();
    let comma = metadata_end(bytes, start)?;
    let meta = &bytes[meta_start..comma];
    let mut parameters = meta.split(|&byte| byte == b';');
    let mime = parameters.next().unwrap_or_default();
    let base64 = parameters
        .next_back()
        .is_some_and(|last| last.eq_ignore_ascii_case(b"base64"));
    let payload_start = comma + 1;
    let payload_end = payload_end(bytes, payload_start, base64, standalone);
    Ok(DataUriMatch {
        range: start..payload_end,
        payload: payload_start..payload_end,
        base64,
        mime_type: sanitize_mime(mime),
    })
}

/// The comma that ends the metadata of the URI whose scheme starts at
/// `start`, or the position at which the candidate failed; see
/// [`parse_after_scheme`].
fn metadata_end(bytes: &[u8], start: usize) -> Result<usize, usize> {
    let mut index = start + SCHEME.len();
    loop {
        count_step();
        let Some(&byte) = bytes.get(index) else {
            return Err(index);
        };
        if byte == b',' {
            return Ok(index);
        }
        if ends_metadata(byte) || is_scheme_at(bytes, index) {
            return Err(index.max(start + 1));
        }
        index += 1;
    }
}

/// Whether the whole of `bytes`, apart from whitespace around it, could be
/// one URI: it starts with the scheme and holds no whitespace or control
/// byte. A non-base64 payload then runs to the end (or to the next URI),
/// since nothing after it can be prose.
fn is_standalone(bytes: &[u8]) -> bool {
    let start = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map_or(start, |last| last + 1);
    is_scheme_at(bytes, start) && !bytes[start..end].iter().copied().any(ends_metadata)
}

/// Bytes that can't be part of a URI's metadata; see the module docs.
fn ends_metadata(byte: u8) -> bool {
    byte.is_ascii_whitespace() || byte.is_ascii_control()
}

/// Where the payload starting at `from` ends; see the module docs.
fn payload_end(bytes: &[u8], from: usize, base64: bool, standalone: bool) -> usize {
    let symbol = |byte| match (base64, standalone) {
        (true, _) => is_base64_symbol(byte),
        (false, true) => !ends_metadata(byte),
        (false, false) => is_uri_symbol(byte),
    };
    let mut index = from;
    while index < bytes.len() && symbol(bytes[index]) && !ends_payload_at(bytes, index, base64) {
        count_step();
        index += 1;
    }
    if !base64 && !standalone {
        while index > from && is_trailing_punctuation(bytes[index - 1]) {
            count_step();
            index -= 1;
        }
    }
    index
}

/// Whether a scheme at `index` ends the payload before it. Any scheme ends
/// a base64 payload. A text payload ends only at one that starts a URI;
/// otherwise its bytes belong to the payload, so they are replaced with it.
/// A failed check stops at the next scheme at the latest, so the bytes it
/// examines are examined by no other check.
fn ends_payload_at(bytes: &[u8], index: usize, base64: bool) -> bool {
    is_scheme_at(bytes, index) && (base64 || metadata_end(bytes, index).is_ok())
}

fn is_base64_symbol(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'_' | b'-' | b'=' | b'%')
}

fn is_uri_symbol(byte: u8) -> bool {
    is_base64_symbol(byte)
        || matches!(
            byte,
            b'.' | b'~' | b'!' | b'$' | b'&' | b'*' | b',' | b';' | b':' | b'?' | b'#' | b'@'
        )
}

fn is_trailing_punctuation(byte: u8) -> bool {
    matches!(byte, b'.' | b',' | b';' | b':' | b'!' | b'?')
}

/// `mime` as reported in [`DataUriMatch::mime_type`].
fn sanitize_mime(mime: &[u8]) -> String {
    if is_mime_token_bytes(mime) {
        // All ASCII, so this is valid UTF-8.
        String::from_utf8_lossy(mime).into_owned()
    } else {
        UNKNOWN_MIME.to_owned()
    }
}

/// Whether `mime` is safe to show as a MIME type: 1 to [`MAX_MIME_LEN`]
/// bytes of MIME token characters and `/`. Anything else, such as an empty
/// string or a value holding a `data:` URI (`:` and `,` aren't token
/// characters), should be shown as [`UNKNOWN_MIME`] or a fixed fallback
/// instead.
pub fn is_mime_token(mime: &str) -> bool {
    !mime.is_empty() && is_mime_token_bytes(mime.as_bytes())
}

/// Like [`is_mime_token`], but empty passes: a URI such as
/// `data:;base64,...` names no media type, which [`sanitize_mime`] keeps.
fn is_mime_token_bytes(mime: &[u8]) -> bool {
    let is_token = |byte: &u8| {
        byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'/' | b'+' | b'-' | b'.' | b'_' | b'!' | b'#' | b'$' | b'&' | b'^'
            )
    };
    mime.len() <= MAX_MIME_LEN && mime.iter().all(is_token)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payloads(text: &str) -> Vec<&str> {
        find_data_uris(text)
            .into_iter()
            .map(|uri| &text[uri.payload])
            .collect()
    }

    #[test]
    fn padding_anywhere_stays_in_the_payload() {
        assert_eq!(
            payloads("data:a;base64,QUFB==SENTINEL x"),
            ["QUFB==SENTINEL"]
        );
    }

    #[test]
    fn a_payload_stops_where_the_next_scheme_starts() {
        let text = "data:a;base64,QUJD==data:b;base64,REVGdata:c;base64,eHk=";
        assert_eq!(payloads(text), ["QUJD==", "REVG", "eHk="]);
        assert_eq!(find_data_uris(text)[1].mime_type, "b");
    }

    #[test]
    fn percent_escapes_are_payload_text_and_never_decoded() {
        let text = "u=data:image/png;base64,AA%2BSECRET%2F%3D&n=1";
        let uris = find_data_uris(text);
        assert_eq!(uris.len(), 1);
        assert_eq!(&text[uris[0].payload.clone()], "AA%2BSECRET%2F%3D");
        assert_eq!(&text[uris[0].range.end..], "&n=1");
    }

    #[test]
    fn an_escaped_comma_in_the_metadata_is_not_the_separator() {
        let text = "data:image/png;name=a%2Cb;base64,QUJDRA==";
        assert_eq!(payloads(text), ["QUJDRA=="]);
        assert_eq!(find_data_uris(text)[0].mime_type, "image/png");
        // `%3B` is not a parameter separator either, and no declaration is
        // needed for the payload to count.
        let undeclared = &find_data_uris("data:image/png%3Bbase64,QUJD")[0];
        assert!(!undeclared.base64);
        assert_eq!(undeclared.mime_type, UNKNOWN_MIME);
        assert_eq!(payloads("data:image/png;base64%2Cx,QUJD"), ["QUJD"]);
    }

    #[test]
    fn text_payloads_are_found_too() {
        let uris = find_data_uris("data:text/plain,hello%20there");
        assert_eq!(uris.len(), 1);
        assert!(!uris[0].base64);
        assert_eq!(uris[0].payload, 16..29);
        assert!(find_data_uris("data:;BASE64,QUJD")[0].base64);
    }

    #[test]
    fn escaped_schemes_are_not_found() {
        assert!(find_data_uris("u=data%3Aimage%2Fpng%3Bbase64%2CQUJD").is_empty());
    }

    #[test]
    fn uris_without_a_comma_are_ignored() {
        assert!(find_data_uris("data:image/png;base64").is_empty());
        assert!(find_data_uris("data: image/png;base64,AAAA").is_empty());
        assert!(find_data_uris("metadata:x").is_empty());
    }

    #[test]
    fn a_scheme_inside_parameters_yields_to_the_inner_uri() {
        let text = "data:foo?x=data:image/png;base64,QUJD";
        let uris = find_data_uris(text);
        assert_eq!(uris.len(), 1);
        assert_eq!(uris[0].mime_type, "image/png");
        assert_eq!(&text[uris[0].payload.clone()], "QUJD");
    }

    /// A payload that isn't base64 runs over the URI characters it can
    /// hold, so a dot or `;` inside it doesn't leave the rest exported.
    /// Sentence punctuation after it, and quotes, parentheses and brackets
    /// around it, stay outside.
    #[test]
    fn text_payloads_run_over_uri_characters() {
        assert_eq!(
            payloads("data:image/svg+xml,%3Csvg%3Eprivate.diagram%3C%2Fsvg%3E"),
            ["%3Csvg%3Eprivate.diagram%3C%2Fsvg%3E"]
        );
        assert_eq!(
            payloads("see data:text/plain,a.b~c!d$e&f*g,h;i:j?k#l@m."),
            ["a.b~c!d$e&f*g,h;i:j?k#l@m"]
        );
        assert_eq!(payloads("(data:,secret.txt), next"), ["secret.txt"]);
        assert_eq!(payloads("'data:,a.b' [data:,c]"), ["a.b", "c"]);
        assert_eq!(payloads("see data:,a.b?!"), ["a.b"]);
        // A base64 payload still stops at the first non-base64 byte.
        assert_eq!(payloads("data:a;base64,QUJD.private"), ["QUJD"]);
        // A redacted payload starts with `[`, so it isn't found again.
        let once = crate::trace_capture::redact_data_uris("data:,a.b.c").into_owned();
        assert_eq!(once, "data:,[omitted 5 bytes]");
        assert_eq!(crate::trace_capture::redact_data_uris(&once), once);
    }

    /// A string that is one URI has no prose to leave alone, so its text
    /// payload runs over parentheses, quotes and trailing punctuation too.
    #[test]
    fn a_standalone_text_payload_runs_to_the_end() {
        assert_eq!(payloads("data:text/plain,one(two)three"), ["one(two)three"]);
        assert_eq!(payloads("  data:,it's[x]\"y\".?!\n"), ["it's[x]\"y\".?!"]);
        assert_eq!(payloads("data:,a(b)data:,c(d)"), ["a(b)", "c(d)"]);
        // Prose around a URI keeps the usual boundary.
        assert_eq!(payloads("data:,one(two) three"), ["one"]);
        assert_eq!(payloads("(data:,diagram), next"), ["diagram"]);
        // A base64 payload keeps its alphabet.
        assert_eq!(payloads("data:a;base64,QUJD(x)"), ["QUJD"]);
        let once =
            crate::trace_capture::redact_data_uris("data:text/plain,one(two)three").into_owned();
        assert_eq!(once, "data:text/plain,[omitted 13 bytes]");
        assert_eq!(crate::trace_capture::redact_data_uris(&once), once);
    }

    /// A scheme inside a text payload ends it only when it starts a URI;
    /// otherwise its bytes would be copied out unredacted.
    #[test]
    fn a_scheme_that_starts_no_uri_stays_in_a_text_payload() {
        assert_eq!(payloads("data:,leftdata:sample"), ["leftdata:sample"]);
        assert_eq!(
            payloads("see data:,leftdata:sample here"),
            ["leftdata:sample"]
        );
        assert_eq!(payloads("data:,xdata:ydata:,z"), ["xdata:y", "z"]);
        // Adjacent URIs are still found separately.
        assert_eq!(payloads("data:,aaadata:,bbb"), ["aaa", "bbb"]);
        assert_eq!(payloads("x data:,aaadata:,bbb y"), ["aaa", "bbb"]);
        // Any scheme still ends a base64 payload.
        assert_eq!(payloads("data:a;base64,QUJDdata:x y"), ["QUJD"]);
        assert_eq!(
            crate::trace_capture::redact_data_uris("data:,leftdata:sample"),
            "data:,[omitted 15 bytes]"
        );
    }

    #[test]
    fn empty_payloads_are_reported() {
        assert_eq!(payloads("data:image/png;base64,"), [""]);
    }

    #[test]
    fn mime_tokens_are_bounded_tokens() {
        assert!(is_mime_token("image/svg+xml"));
        assert!(!is_mime_token("data:text/plain,U0VOU0lUSVZF"));
        assert!(!is_mime_token("image/png data"));
        assert!(is_mime_token(&"a".repeat(MAX_MIME_LEN)));
        assert!(!is_mime_token(&"a".repeat(MAX_MIME_LEN + 1)));
        assert!(!is_mime_token(""));
    }

    #[test]
    fn untrusted_media_types_are_replaced() {
        let long = format!("data:{};base64,QUJD", "a".repeat(MAX_MIME_LEN + 1));
        for text in [
            "data:text%22/plain;base64,QUJD",
            "data:a]b;base64,QUJD",
            long.as_str(),
        ] {
            let uris = find_data_uris(text);
            assert_eq!(uris.len(), 1, "{text}");
            assert_eq!(uris[0].mime_type, UNKNOWN_MIME, "{text}");
        }
        assert_eq!(find_data_uris("data:;base64,QUJD")[0].mime_type, "");
    }

    /// Bytes examined while scanning `text`.
    fn steps_for(text: &str) -> (usize, usize) {
        STEPS.with(|steps| steps.set(0));
        let found = find_data_uris(text).len();
        (found, STEPS.with(std::cell::Cell::get))
    }

    /// Counts the bytes examined rather than timing the scan: a scan that
    /// went back over failed candidates would examine some bytes many times.
    #[test]
    fn scanning_examines_each_byte_a_bounded_number_of_times() {
        let units = [
            "data:%",
            "data:%0",
            "data:",
            "data:a;",
            "data:;base64",
            "data:a'b\\\"c",
            "data:a ",
            "d",
            "data:a;base64,QUJD ",
            "data:a,",
            "data:a,x.",
            "data:a,....",
            "data:,xdata:y",
            "data:,data:",
            "data:,(x)",
        ];
        for unit in units {
            for k in [1_000, 20_000] {
                let text = unit.repeat(k);
                let (_, steps) = steps_for(&text);
                assert!(
                    steps <= 3 * text.len() + 1,
                    "{unit:?} x {k}: {steps} steps for {} bytes",
                    text.len()
                );
            }
        }
        assert_eq!(steps_for(&"data:a;base64,QUJD ".repeat(1_000)).0, 1_000);
        // One comma-free text payload full of schemes that start no URI,
        // alone or in prose: checking each scheme stops at the next one,
        // rather than running on to the end of the text.
        for tail in ["data:", "xdata:y"] {
            for k in [1_000, 20_000] {
                for text in [
                    format!("data:,{}", tail.repeat(k)),
                    format!("see data:,{} here", tail.repeat(k)),
                ] {
                    let (found, steps) = steps_for(&text);
                    assert_eq!(found, 1, "{tail:?} x {k}");
                    assert!(
                        steps <= 3 * text.len() + 1,
                        "{tail:?} x {k}: {steps} steps for {} bytes",
                        text.len()
                    );
                }
            }
        }
    }

    #[test]
    fn quotes_apostrophes_and_backslashes_stay_in_the_metadata() {
        for text in [
            "data:image/png;name=O'Brien.png;base64,QUJDRA==",
            "data:text/plain;charset=\"utf-8\",QUJDRA==",
            "data:image/png;name=C:\\x\\y.png;base64,QUJDRA==",
            "data:image/png;name=<a>`b`;base64,QUJDRA==",
        ] {
            let uris = find_data_uris(text);
            assert_eq!(uris.len(), 1, "{text}");
            assert_eq!(&text[uris[0].payload.clone()], "QUJDRA==", "{text}");
            assert_eq!(uris[0].range, 0..text.len(), "{text}");
        }
        let quoted = &find_data_uris("data:text/plain;charset=\"utf-8\",QUJD")[0];
        assert_eq!(quoted.mime_type, "text/plain");
    }

    #[test]
    fn whitespace_and_control_bytes_end_the_metadata() {
        assert!(find_data_uris("metadata: a, b").is_empty());
        assert!(find_data_uris("data:a\tb,QUJD").is_empty());
        assert!(find_data_uris("data:a\u{1}b,QUJD").is_empty());
    }

    #[test]
    fn the_scan_resumes_after_an_aborted_candidate() {
        // Aborted at the space, then at the inner scheme.
        let text = "data:x y data:z data:image/png;base64,QUJD tail";
        let uris = find_data_uris(text);
        assert_eq!(uris.len(), 1);
        assert_eq!(&text[uris[0].range.clone()], "data:image/png;base64,QUJD");
        // Aborted at a line break, with no other scheme in between.
        let text = "see data:a\nimage data:b;base64,REVG";
        assert_eq!(payloads(text), ["REVG"]);
        // A candidate with no comma at all ends at the end of the text.
        assert_eq!(payloads("data:a,QUJD data:b"), ["QUJD"]);
    }
}
