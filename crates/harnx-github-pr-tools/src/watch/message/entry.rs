// SPDX-License-Identifier: MIT OR Apache-2.0

//! Text for one event, full or on one line.

use crate::watch::event::Event;

/// Characters of a comment or review body shown in a full entry.
const EXCERPT_CHARS: usize = 2000;
/// Characters of a one-line entry.
const ONE_LINE_CHARS: usize = 200;
const SHORT_SHA: usize = 7;
const ELLIPSIS: &str = "…";

/// The entry's first line: what happened, who, where.
pub(super) fn title(event: &Event) -> String {
    match event {
        Event::Comment { author, url, .. } => format!("Comment by @{author} {url}"),
        Event::ReviewComment {
            author,
            path,
            line,
            url,
            ..
        } => format!(
            "Review comment by @{author}{} {url}",
            location(path.as_deref(), *line)
        ),
        Event::Review {
            author, state, url, ..
        } => format!(
            "Review by @{author} ({}) {url}",
            state.to_lowercase().replace('_', " ")
        ),
        Event::CheckFailed {
            name,
            conclusion,
            sha,
            url,
            ..
        } => format!(
            "Check failed: {name} ({conclusion}) on {}{}",
            sha.get(..SHORT_SHA).unwrap_or(sha),
            url.as_deref().map(|u| format!(" {u}")).unwrap_or_default()
        ),
        Event::StatusFailed {
            context,
            state,
            sha,
            description,
            url,
            ..
        } => format!(
            "Status failed: {context} ({state}) on {}{}{}",
            sha.get(..SHORT_SHA).unwrap_or(sha),
            description
                .as_deref()
                .map(|d| format!(": {d}"))
                .unwrap_or_default(),
            url.as_deref().map(|u| format!(" {u}")).unwrap_or_default()
        ),
        Event::Conflict => {
            "Merge conflict: the pull request no longer merges cleanly with its base.".to_owned()
        }
        Event::Closed { merged: true } => "The pull request was merged.".to_owned(),
        Event::Closed { merged: false } => {
            "The pull request was closed without merging.".to_owned()
        }
    }
}

fn location(path: Option<&str>, line: Option<u64>) -> String {
    match (path, line) {
        (Some(path), Some(line)) => format!(" on {path}:{line}"),
        (Some(path), None) => format!(" on {path}"),
        _ => String::new(),
    }
}

fn body(event: &Event) -> &str {
    match event {
        Event::Comment { body, .. }
        | Event::ReviewComment { body, .. }
        | Event::Review { body, .. } => body.trim(),
        _ => "",
    }
}

/// Title plus the quoted body excerpt.
pub(super) fn full(event: &Event) -> String {
    let quoted: String = excerpt(body(event), EXCERPT_CHARS, "\n")
        .lines()
        .map(|line| format!("\n> {line}"))
        .collect();
    format!("{}{quoted}", title(event))
}

/// Title plus the start of the body, on one line.
pub(super) fn one_line(event: &Event) -> String {
    let text = body(event).split_whitespace().collect::<Vec<_>>().join(" ");
    let line = [title(event), text]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(": ");
    excerpt(&line, ONE_LINE_CHARS, "")
}

/// The first `max` characters of `text`, then `separator` and an ellipsis if cut.
fn excerpt(text: &str, max: usize, separator: &str) -> String {
    let kept: String = text.chars().take(max).collect();
    if kept.len() < text.len() {
        format!("{kept}{separator}{ELLIPSIS}")
    } else {
        kept
    }
}
