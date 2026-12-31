// SPDX-License-Identifier: MIT OR Apache-2.0

//! Telling a model's answer from thoughts that come in the same text.

use harnx_core::text::THINK_TAG_PAIRS;

/// What harnx puts around thoughts when a provider sends them during the answer. The end has a
/// line of its own and is followed by a blank one, which tells it from a tag the answer is about.
const START: &str = "<think>\n";
const END: &str = "</think>";
const AFTER_END: &str = "\n\n";

/// The answer in the full text of a model call.
pub(super) fn of(text: &str) -> String {
    without_thoughts(text, false)
}

/// The part of the answer that is certain when only `text` has come so far. More text only
/// ever adds to it.
pub(super) fn so_far(text: &str) -> String {
    without_thoughts(text, true)
}

fn without_thoughts(text: &str, ongoing: bool) -> String {
    let mut rest = after_leading_thoughts(text, ongoing);
    let mut answer = String::new();
    while let Some((before, thought)) = rest.split_once(START) {
        answer.push_str(before);
        let Some((_, after)) = split_at_end(thought, ongoing) else {
            // The answer may show the tag, so nothing is dropped unless the thought ends.
            if !ongoing {
                answer.push_str(&rest[before.len()..]);
            }
            return answer;
        };
        if ongoing && after.len() < AFTER_END.len() && AFTER_END.starts_with(after) {
            return answer;
        }
        if let Some(after) = after.strip_prefix(AFTER_END) {
            answer.push_str(AFTER_END);
            rest = after;
        } else {
            answer.push_str(&rest[before.len()..rest.len() - after.len()]);
            rest = after;
        }
    }
    let undecided = if ongoing { start_of_tag(rest) } else { 0 };
    answer.push_str(&rest[..rest.len() - undecided]);
    answer
}

/// Divide the text after [`START`] at the end of the thought. `None` if it doesn't end, or if
/// more text has to decide that.
///
/// harnx writes [`END`] on a line of its own, so in other places it belongs to the thought. But
/// a model that writes the tags itself may end its thought there, which shows only when no such
/// line follows, or when another thought starts before it.
fn split_at_end(thought: &str, ongoing: bool) -> Option<(&str, &str)> {
    let first = thought.split_once(END);
    let own_line = thought.match_indices(END).find_map(|(at, _)| {
        let (before, after) = (&thought[..at], &thought[at + END.len()..]);
        let is_own_line = (before.is_empty() || before.ends_with('\n'))
            && (after.is_empty() || after.starts_with('\n'));
        is_own_line.then_some((before, after))
    });
    match own_line {
        Some((before, _)) => {
            let another = before.find(START);
            first
                .filter(|(before, _)| another.is_some_and(|start| before.len() < start))
                .or(own_line)
        }
        None if ongoing => None,
        None => first,
    }
}

/// Most thoughts come before the answer, and models write some of the tags themselves. A
/// thought that was cut off is left out too, but a tag with text after it on the same line may
/// be the answer.
fn after_leading_thoughts(text: &str, ongoing: bool) -> &str {
    let mut rest = without_blank_start(text);
    while let Some((thought, end)) = THINK_TAG_PAIRS
        .iter()
        .find_map(|(start, end)| Some((rest.trim_start().strip_prefix(start)?, end)))
    {
        let divided = match rest.trim_start().strip_prefix(START) {
            Some(thought) => split_at_end(thought, ongoing),
            None => thought.split_once(end),
        };
        match divided {
            // What is left of the line with the tag has no indentation.
            Some((_, after)) => {
                rest = without_blank_start(after.trim_start_matches([' ', '\t']));
            }
            None if ongoing || thought.starts_with('\n') => return "",
            None => return rest,
        }
    }
    let undecided = ongoing
        && THINK_TAG_PAIRS
            .iter()
            .any(|(start, _)| start.starts_with(rest.trim_start()));
    if undecided {
        ""
    } else {
        rest
    }
}

/// `text` without the blank lines it starts with. The first other line keeps its spaces, because
/// they may make it code.
fn without_blank_start(text: &str) -> &str {
    let start = text.trim_start();
    let blank = &text[..text.len() - start.len()];
    match blank.rfind('\n') {
        _ if start.is_empty() => "",
        Some(line_end) => &text[line_end + 1..],
        None => text,
    }
}

/// How many bytes at the end of `text` may be the beginning of [`START`].
fn start_of_tag(text: &str) -> usize {
    (1..START.len())
        .rev()
        .find(|&length| text.ends_with(&START[..length]))
        .unwrap_or(0)
}
