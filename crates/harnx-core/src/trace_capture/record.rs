//! Writing a content attribute and its companions on a span.

use serde_json::Value;
use tracing::Span;

use super::{shrink, ShrinkPolicy, Shrunk};

/// `harnx.<attr>.bytes`: the value's serialized size before placeholders,
/// exclusion and shrinking.
pub fn bytes_field(attr: &str) -> String {
    format!("harnx.{attr}.bytes")
}

/// `harnx.<attr>.truncated`: whether anything was cut, dropped or replaced.
pub fn truncated_field(attr: &str) -> String {
    format!("harnx.{attr}.truncated")
}

/// `harnx.<attr>.omitted`: how many array elements were dropped, recorded
/// only when some were.
pub fn omitted_field(attr: &str) -> String {
    format!("harnx.{attr}.omitted")
}

/// Record a shrunk attribute on `span`: `<attr>` (the JSON),
/// `harnx.<attr>.bytes` (`original_bytes`, as i64), `harnx.<attr>.truncated`
/// and, when elements were dropped, `harnx.<attr>.omitted` (i64).
///
/// `original_bytes` is the caller's measure ([`super::serialized_len`]) of
/// the value before placeholders and exclusion replaced anything. The span
/// must declare all four fields when it is created; `tracing` ignores
/// records of undeclared fields.
pub fn record_content(span: &Span, attr: &str, original_bytes: usize, shrunk: &Shrunk) {
    if span.is_disabled() {
        return;
    }
    span.record(attr, shrunk.json.as_str());
    span.record(
        bytes_field(attr).as_str(),
        saturating_i64(original_bytes as u64),
    );
    span.record(truncated_field(attr).as_str(), shrunk.truncated);
    if shrunk.omitted > 0 {
        span.record(omitted_field(attr).as_str(), saturating_i64(shrunk.omitted));
    }
}

/// [`shrink`] `value` to `max_bytes` with the policy for `attr`
/// ([`ShrinkPolicy::for_attribute`]; other names are treated as tool values)
/// and [`record_content`] it. Does nothing, not even shrinking, when `span`
/// is disabled.
// qual:allow(iosp) — skips disabled spans before shrinking and recording.
pub fn record_value(
    span: &Span,
    attr: &str,
    value: Value,
    original_bytes: usize,
    max_bytes: usize,
) {
    if span.is_disabled() {
        return;
    }
    let policy = ShrinkPolicy::for_attribute(attr).unwrap_or(ShrinkPolicy::ToolValue);
    record_content(
        span,
        attr,
        original_bytes,
        &shrink(value, policy, max_bytes),
    );
}

fn saturating_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}
