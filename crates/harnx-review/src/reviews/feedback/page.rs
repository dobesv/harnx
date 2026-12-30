// SPDX-License-Identifier: MIT OR Apache-2.0

//! One page of a feedback text.

use super::{current_plan::CurrentPlan, FeedbackQuery, PAGE_BYTES};
use crate::{
    error::{Error, Result},
    model::ReviewTarget,
    reviews::model::ReviewVersion,
};
use serde_json::{json, Value};

// Reserve numeric-width growth and the ready flag added after sizing the envelope.
const ENVELOPE_HEADROOM: usize = 64;
const MAX_JSON_ESCAPE_BYTES: usize = 6;
const MAX_UTF8_CHARACTER_BYTES: usize = 4;

/// Which feedback a page belongs to.
pub(super) struct Pins<'a> {
    pub target: &'a ReviewTarget,
    pub generation: &'a str,
    pub revision: u64,
}

impl<'a> Pins<'a> {
    pub fn new(target: &'a ReviewTarget, stored: &'a ReviewVersion, revision: u64) -> Self {
        Self {
            target,
            generation: &stored.review.generation,
            revision,
        }
    }
}

/// Where in `text` the page starts. An error if no page can start there.
pub(super) fn check_offset(query: &FeedbackQuery, text: &str) -> Result<usize> {
    let offset = query.byte_offset.unwrap_or(0);
    if text.is_char_boundary(offset) {
        return Ok(offset);
    }
    Err(Error::invalid(
        "byte_offset must be a returned next_byte_offset for this revision",
    ))
}

/// The part of `text` that starts at the query's offset, with what is needed to ask for the next.
pub(super) fn feedback_page(
    pins: &Pins,
    query: &FeedbackQuery,
    text: &str,
    plan: Option<&CurrentPlan>,
) -> Result<Value> {
    let offset = check_offset(query, text)?;
    let mut page = json!({
        "format": "submitted_review_json",
        "generation": pins.generation,
        "revision": pins.revision,
        "comment_id": query.comment_id,
        // Always true now that unlinked targets are refused; kept for existing readers.
        "review_exists": true,
        "byte_offset": offset,
        "total_bytes": text.len(),
        "next_byte_offset": null,
        "text": "",
    });
    match pins.target {
        ReviewTarget::Commit { repo_id, head_sha } => {
            page["repo_id"] = json!(repo_id);
            page["head_sha"] = json!(head_sha);
        }
        ReviewTarget::Plan { plan_url } => page["plan_url"] = json!(plan_url),
        _ => return Err(Error::invalid("unsupported feedback target")),
    }
    if let Some(plan) = plan {
        plan.add_to(&mut page);
    }
    // Six bytes per input byte covers JSON escaping. Leave room for identifiers and numbers.
    let overhead = serde_json::to_vec(&page)
        .map_err(|_| Error::internal())?
        .len()
        + ENVELOPE_HEADROOM;
    let available = PAGE_BYTES
        .checked_sub(overhead)
        .filter(|n| *n >= MAX_JSON_ESCAPE_BYTES * MAX_UTF8_CHARACTER_BYTES)
        .ok_or_else(|| Error::limit("feedback target metadata exceeds page budget"))?;
    let mut end = text
        .len()
        .min(offset.saturating_add(available / MAX_JSON_ESCAPE_BYTES));
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    page["text"] = json!(&text[offset..end]);
    page["next_byte_offset"] = json!((end < text.len()).then_some(end));
    Ok(page)
}
