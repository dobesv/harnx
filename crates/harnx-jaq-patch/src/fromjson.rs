//! A depth-bounded `fromjson`.
//!
//! jaq-json's `fromjson` hands the string to a parser that recurses once per
//! nesting level with no limit. A patch such as `.requestState |= fromjson`
//! parses text the upstream or client chose, so a string of a few hundred
//! thousand `[` would overflow the stack and abort the process. This
//! replacement scans the text first and refuses anything nested deeper than
//! [`MAX_FROMJSON_DEPTH`] before the recursive parser sees it.

use bytes::Bytes;
use jaq_core::box_iter::box_once;
use jaq_core::native::{run, v, Fun};
use jaq_core::{data, Exn, ValXs};
use jaq_json::{bytes_valrs, read, Error, Val};

use crate::limits::MAX_PATCH_DOCUMENT_DEPTH;

/// Deepest array/object nesting `fromjson` accepts. Anything deeper would
/// fail the default per-stage depth limit anyway.
pub(crate) const MAX_FROMJSON_DEPTH: usize = MAX_PATCH_DOCUMENT_DEPTH;

pub(crate) const NAME: &str = "fromjson";

type Data = data::JustLut<Val>;

/// The `fromjson` native installed in place of jaq-json's.
pub(crate) fn fromjson() -> Fun<Data> {
    run((NAME, v(0), |cv| parse_json_string(cv.1)))
}

fn parse_json_string<'a>(input: Val) -> ValXs<'a, Val> {
    checked_bytes(input).map_or_else(|error| box_once(Err(error)), parse_bytes)
}

/// The input's text, if it is a string that doesn't nest too deeply.
fn checked_bytes<'a>(input: Val) -> Result<Bytes, Exn<'a, Val>> {
    // jaq's type error carries the rejected value, which `catch` would hand
    // back to the patch; the static text doesn't.
    let bytes = input
        .try_as_utf8_bytes_owned()
        .map_err(|_| Exn::from(Error::str("fromjson input is not a string")))?;
    let shallow = fits_depth(&bytes).then_some(bytes);
    shallow.ok_or_else(|| Exn::from(Error::str("fromjson input nests too deeply")))
}

fn fits_depth(text: &[u8]) -> bool {
    !nests_deeper_than(text, MAX_FROMJSON_DEPTH)
}

fn parse_bytes<'a>(bytes: Bytes) -> ValXs<'a, Val> {
    let parsed = bytes_valrs(bytes, |text| Box::new(values_until_error(text)));
    Box::new(parsed.map(|value| value.map_err(Exn::from)))
}

/// The values in `text`, ending with the first parse error.
///
/// jaq-json's `parse_many` keeps parsing after an error, from wherever the
/// failed value left the lexer. That can be inside what [`nests_deeper_than`]
/// read as a string (after a bad escape such as `\q`), so brackets the scan
/// skipped would reach the recursive parser, and an expression that drops
/// the error (`fromjson + empty`) would keep pulling values. Dropping the
/// parser at the first error means it never reads past that point.
fn values_until_error(text: &[u8]) -> impl Iterator<Item = Result<Val, Error>> + '_ {
    let mut values = Some(read::parse_many(text));
    std::iter::from_fn(move || {
        let value = values.as_mut()?.next()?;
        if value.is_err() {
            values = None;
        }
        // The error text is static: jaq's own message quotes the input.
        Some(value.map_err(|_| Error::str("fromjson input is not JSON")))
    })
}

/// Whether `text` opens more than `limit` arrays/objects at once.
///
/// This over-approximates jaq's parser and never under-counts: brackets
/// inside valid strings and `#` comments are skipped exactly as the parser
/// skips them, and anything else that isn't valid JSON ends parsing (see
/// [`values_until_error`]) before it can nest further, so counting past it
/// only makes the check stricter.
fn nests_deeper_than(text: &[u8], limit: usize) -> bool {
    let mut depth = 0usize;
    let mut bytes = text.iter();
    while let Some(&byte) = bytes.next() {
        match byte {
            b'"' => skip_string(&mut bytes),
            b'#' => skip_comment(&mut bytes),
            b'[' | b'{' => {
                depth += 1;
                if depth > limit {
                    return true;
                }
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    false
}

/// Skip to just past the closing quote; a backslash escapes the next byte.
fn skip_string<'a>(bytes: &mut impl Iterator<Item = &'a u8>) {
    while let Some(&byte) = bytes.next() {
        match byte {
            b'\\' => {
                bytes.next();
            }
            b'"' => return,
            _ => {}
        }
    }
}

/// Skip a `#` comment, which jaq's JSON reader accepts and ends at a newline.
fn skip_comment<'a>(bytes: &mut impl Iterator<Item = &'a u8>) {
    for &byte in bytes.by_ref() {
        if byte == b'\n' {
            return;
        }
    }
}
