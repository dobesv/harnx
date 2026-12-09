//! Following JSON Pointer tokens through validated JSON source bytes, from an
//! outline entry down to a value the outline did not index.
use crate::json_scan::{key_text, members, stream_values, value_kind, value_start, Member};
use crate::segments::{segment, Segment};
use crate::{Entry, Format, PARSE_BUDGET};
use std::ops::Range;
use std::time::Instant;

pub(crate) const AMBIGUOUS: &str = "Ambiguous data path: an ancestor has duplicate keys. Request an outline and select the desired entry ID.";

/// RFC 6901 array index: `0` or digits without a leading zero.
fn array_index(token: &str) -> Option<usize> {
    let canonical = token == "0" || (!token.starts_with('0') && !token.is_empty());
    canonical
        .then(|| token.bytes().all(|b| b.is_ascii_digit()))
        .filter(|digits| *digits)
        .and_then(|_| token.parse().ok())
}

/// Follow `tokens` from `ancestor`. Returns the span and kind of the target;
/// `None` when the path does not exist or leaves JSON.
pub(crate) fn walk(
    source: &str,
    format: Format,
    ancestor: &Entry,
    tokens: &[String],
) -> Result<Option<(Range<usize>, &'static str)>, String> {
    let bytes = source.as_bytes();
    if ancestor.kind == "text" {
        return Ok(None);
    }
    let (mut span, rest) = if ancestor.kind == "stream" {
        let Some(n) = array_index(&tokens[0]) else {
            return Ok(None);
        };
        match stream_member(source, format, n) {
            Some((span, "text")) if tokens.len() == 1 => return Ok(Some((span, "text"))),
            Some((span, "json")) => (span, &tokens[1..]),
            _ => return Ok(None),
        }
    } else {
        (ancestor.start_byte..ancestor.end_byte, tokens)
    };
    for token in rest {
        let start = value_start(bytes, &span);
        let found = members(bytes, start, span.end);
        match child(source, bytes[start], found, token)? {
            Some(member) => span = member,
            None => return Ok(None),
        }
    }
    let start = value_start(bytes, &span);
    Ok(Some((span, value_kind(bytes[start]))))
}

/// Record `n` of an NDJSON stream or segment `n` of mixed text.
fn stream_member(source: &str, format: Format, n: usize) -> Option<(Range<usize>, &'static str)> {
    if format == Format::Ndjson {
        let values = stream_values(source.as_bytes(), source.len());
        return values.into_iter().nth(n).map(|span| (span, "json"));
    }
    match segment(source, Instant::now() + PARSE_BUDGET)?
        .into_iter()
        .nth(n)?
    {
        Segment::Text(span) => Some((span, "text")),
        Segment::Json(span) => Some((span, "json")),
    }
}

fn child(
    source: &str,
    open: u8,
    found: Vec<Member>,
    token: &str,
) -> Result<Option<Range<usize>>, String> {
    if open == b'[' {
        return Ok(array_index(token).and_then(|n| found.into_iter().nth(n).map(|m| m.span)));
    }
    let mut hits = found.into_iter().filter(|member| {
        member
            .key
            .as_ref()
            .and_then(|key| key_text(source, key))
            .is_some_and(|key| key == token)
    });
    let hit = hits.next().map(|member| member.span);
    if hits.next().is_some() {
        return Err(AMBIGUOUS.into());
    }
    Ok(hit)
}
