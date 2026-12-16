// SPDX-License-Identifier: MIT OR Apache-2.0

//! `since` and `next_since` for `list_pull_request_comments`: parsing the caller's time
//! and saying where a cut list continues.

use crate::tools::fail;
use chrono::{DateTime, SecondsFormat, Utc};
use harnx_toolset::ToolInvokeError;
use serde_json::Value;

/// Reserved for `next_since` while fitting; wider than any GitHub timestamp.
const SINCE_PLACEHOLDER: &str = "0000-00-00T00:00:00.000000000+00:00";

/// Reserved for `same_second_skipped` while fitting; wider than any count.
const SKIPPED_PLACEHOLDER: u64 = u64::MAX;

/// Reserves room for the continuation fields before the list is fitted.
pub(super) fn reserve(result: &mut Value) {
    result["next_since"] = SINCE_PLACEHOLDER.into();
    result["same_second_skipped"] = SKIPPED_PLACEHOLDER.into();
}

/// Replaces the reserved fields: `next_since` from `next` (moved past a second a repeated
/// call would start at again) and `same_second_skipped` only when that happened.
pub(super) fn finish(
    result: &mut Value,
    next: Option<DateTime<Utc>>,
    times: &[DateTime<Utc>],
    listed: (usize, Option<DateTime<Utc>>),
) {
    let next = advance(result, next, times, listed);
    if result["same_second_skipped"] == SKIPPED_PLACEHOLDER {
        if let Some(object) = result.as_object_mut() {
            object.remove("same_second_skipped");
        }
    }
    set_next_since(result, next.as_ref());
}

/// Moves `next` past the second a repeated call would start at again, if needed.
///
/// `next_since` has whole-second precision and `since` keeps items at that second, so
/// when every listed item shares the second of the first one left out, calling again
/// would return the same list forever. Then `next_since` is the following second and the
/// unlisted items of that second are skipped; `same_second_skipped` counts them.
/// When items were kept but none fit, nothing moves: a larger budget is what's needed.
fn advance(
    result: &mut Value,
    next: Option<DateTime<Utc>>,
    times: &[DateTime<Utc>],
    (included, since): (usize, Option<DateTime<Utc>>),
) -> Option<DateTime<Utc>> {
    let floor = match (included, times.first()) {
        (0, Some(_)) => None,
        (0, None) => since,
        (_, first) => first.copied(),
    };
    let (Some(next), Some(floor)) = (next, floor) else {
        return next;
    };
    if next.timestamp() > floor.timestamp() {
        return Some(next);
    }
    let second = floor.timestamp();
    let skipped = times[included.min(times.len())..]
        .iter()
        .filter(|at| at.timestamp() == second)
        .count();
    result["same_second_skipped"] = skipped.into();
    Some(DateTime::from_timestamp(second + 1, 0).unwrap_or(next))
}

/// `next_since` is the time of the first item left out, or absent when none was.
fn set_next_since(result: &mut Value, next: Option<&DateTime<Utc>>) {
    match (next, result.as_object_mut()) {
        (Some(next), Some(object)) => {
            object.insert(
                "next_since".into(),
                next.to_rfc3339_opts(SecondsFormat::Secs, true).into(),
            );
        }
        (None, Some(object)) => {
            object.remove("next_since");
        }
        (_, None) => {}
    }
}

pub(super) fn parse_since(since: &str) -> Result<DateTime<Utc>, ToolInvokeError> {
    DateTime::parse_from_rfc3339(since)
        .map(|at| at.with_timezone(&Utc))
        .map_err(|error| fail(format!("invalid_request: since must be an ISO 8601 time like 2024-05-01T12:00:00Z: {error}")))
}
