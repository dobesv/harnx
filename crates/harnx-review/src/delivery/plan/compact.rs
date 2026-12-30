// SPDX-License-Identifier: MIT OR Apache-2.0

//! Plan feedback over the 64 KiB prompt limit. The shared reader provides complete text, so
//! every comment keeps as much of its body as fits: the room left is shared between the
//! comments still to come, and each body and quote is cut short to its share.

use super::{push_plan_comment, Current};
use crate::{
    delivery::plan_quote::{has_quote, QUOTE_NOTICE},
    reviews::{agent_view::AgentThread, model::AnchorLocation, projection::MACHINE_BYTES},
};
use std::{collections::BTreeMap, fmt::Write as _};

/// Room a comment gets however many follow it, so a long tail of comments still shows the
/// start of each body; comments past the limit are counted instead.
const MIN_COMMENT_BYTES: usize = 1024;
/// Part of a comment's share its quote may use; the body is the reviewer's request.
const QUOTE_SHARE_DIVISOR: usize = 4;
/// Room kept for the marker that ends cut text.
const CUT_MARKER_BYTES: usize = 64;

pub(super) fn compact_plan_feedback(
    head: String,
    comments: &[AgentThread],
    current: &BTreeMap<String, Current>,
    instructions: &str,
) -> String {
    let mut text = head;
    let _ = writeln!(
        text,
        "\n{} submitted comment(s), larger than 64 KiB together: long bodies and quotes are \
         cut short. Read complete feedback with reviews_feedback using the exact arguments above \
         before acting; it includes comments left out below.",
        comments.len()
    );
    if comments.iter().any(has_quote) {
        let _ = writeln!(text, "\n{QUOTE_NOTICE}");
    }
    for (listed, comment) in comments.iter().enumerate() {
        let left = comments.len() - listed;
        let rest = format!("\n... and {left} more\n");
        // The last comment needs no room for a "more" line after it.
        let reserve = if left > 1 { rest.len() } else { 0 };
        let room = MACHINE_BYTES.saturating_sub(text.len() + instructions.len() + reserve);
        let piece = shortened(comment, current, (room / left).max(MIN_COMMENT_BYTES));
        if piece.len() > room {
            text.push_str(&rest);
            break;
        }
        text.push_str(&piece);
    }
    text.push_str(instructions);
    text
}

/// `comment` as [`push_plan_comment`] writes it, cut to about `share` bytes.
fn shortened(comment: &AgentThread, current: &BTreeMap<String, Current>, share: usize) -> String {
    let mut comment = comment.clone();
    if let AnchorLocation::Plan { plan } = &mut comment.anchor.location {
        if let Some(quote) = &mut plan.quote {
            quote.text = cut(&quote.text, share / QUOTE_SHARE_DIVISOR);
        }
    }
    if let Some(body) = comment.body.take() {
        comment.body = Some(String::new());
        let mut frame = String::new();
        push_plan_comment(&mut frame, &comment, current);
        comment.body = Some(cut(&body, share.saturating_sub(frame.len())));
    }
    let mut piece = String::new();
    push_plan_comment(&mut piece, &comment, current);
    piece
}

/// `text` if it fits in `max` bytes, else its start and a marker saying how much was cut.
/// Text the marker wouldn't shorten stays whole.
fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max.saturating_sub(CUT_MARKER_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = format!(
        "{}\n[cut short: {} more bytes in the review]",
        &text[..end],
        text.len() - end
    );
    if cut.len() < text.len() {
        cut
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comment(body: &str, quote: &str) -> AgentThread {
        serde_json::from_value(serde_json::json!({
            "id": "c0",
            "author": {"kind": "github", "github_user_id": 5, "login": "alice"},
            "content_version": 1,
            "version": 2,
            "body": body,
            "anchor": {
                "plan": {
                    "item_url": "cid:plan:pantheon%2Fdaedalus/abcDEF/review-me/tasks/t1",
                    "revision": 3,
                    "lines": {"start": 1, "end": 2},
                    "quote": {"start": 1, "end": 2, "text": quote},
                },
                "url": "http://localhost/plans/p#c0",
            },
            "replies": [],
            "completed": false,
            "created_at": "2026-12-11T00:00:00Z",
            "updated_at": "2026-12-11T00:00:00Z",
        }))
        .unwrap()
    }

    #[test]
    fn a_long_quote_gets_a_quarter_of_the_share_and_the_body_the_rest() {
        let share = 8 * 1024;
        let piece = shortened(
            &comment(&"b".repeat(20 * 1024), &"q".repeat(20 * 1024)),
            &BTreeMap::new(),
            share,
        );
        assert!(piece.len() <= share, "{}", piece.len());
        let quoted = piece.matches('q').count();
        assert!(quoted <= share / QUOTE_SHARE_DIVISOR, "{quoted}");
        assert!(
            quoted > share / QUOTE_SHARE_DIVISOR - 2 * CUT_MARKER_BYTES,
            "{quoted}"
        );
        assert!(
            piece.matches('b').count() > share / 2,
            "the body keeps the rest"
        );
        assert_eq!(piece.matches("[cut short:").count(), 2, "{piece}");
    }

    #[test]
    fn the_last_comment_needs_no_room_for_a_more_line() {
        let instructions = "\ninstructions\n";
        let comments = [comment(&"b".repeat(20 * 1024), "q")];
        let none = BTreeMap::new();
        // With no room at all, the output is the head, the header, the "more" line and the
        // instructions; that measures the header.
        let tiny = compact_plan_feedback("h".repeat(MACHINE_BYTES), &comments, &none, instructions);
        let more = "\n... and 1 more\n";
        assert!(tiny.contains(more), "{tiny}");
        let header = tiny.len() - MACHINE_BYTES - more.len() - instructions.len();
        // Leave exactly the room the minimum-share piece needs. Reserving room for a "more"
        // line here would push the only comment out.
        let piece = shortened(&comments[0], &none, MIN_COMMENT_BYTES);
        let head = "h".repeat(MACHINE_BYTES - header - instructions.len() - piece.len());
        let text = compact_plan_feedback(head, &comments, &none, instructions);
        assert_eq!(text.len(), MACHINE_BYTES);
        assert!(
            text.contains("comment_id: c0") && !text.contains(" more\n"),
            "{text}"
        );
        assert!(text.ends_with(instructions));
    }

    #[test]
    fn cut_never_lengthens_text() {
        let short = "x".repeat(CUT_MARKER_BYTES / 2);
        assert_eq!(cut(&short, 1), short);
    }

    #[test]
    fn cut_keeps_whole_characters_and_reports_the_rest() {
        assert_eq!(cut("short", 10), "short");
        let long = "é".repeat(100);
        let text = cut(&long, CUT_MARKER_BYTES + 5);
        assert!(text.starts_with("éé\n[cut short: 196 more bytes"), "{text}");
        assert!(text.len() <= CUT_MARKER_BYTES + 5);
    }
}
