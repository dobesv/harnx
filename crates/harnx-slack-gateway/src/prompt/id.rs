// SPDX-License-Identifier: MIT OR Apache-2.0

//! The IDs of prompts that come from Slack messages.

use crate::{render::SLACK_PROMPT_PREFIX, slack::ts_token};

/// The ID that a message's prompt gets, unless it missed its turn.
pub fn first(channel: &str, ts: &str) -> String {
    format!("{SLACK_PROMPT_PREFIX}{channel}-{}", ts_token(ts))
}

/// The ID after `number - 1` others that missed their turn.
pub fn later(first: &str, number: usize) -> String {
    format!("{first}-{number}")
}

/// Whether the ID is `first` or one of those that follow it.
pub fn is_one_of(id: &str, first: &str) -> bool {
    id.strip_prefix(first)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
}

/// Whether the ID is one of a message in `channel` that was sent at `ts` or later.
pub fn is_sent_since(id: &str, channel: &str, ts: &str) -> bool {
    let prefix = first(channel, "");
    let sent = id.strip_prefix(prefix.as_str()).and_then(time);
    let since = time(&ts_token(ts));
    sent.zip(since).is_some_and(|(sent, since)| sent >= since)
}

/// The seconds and the count of a `ts` whose parts are separated by `-`. More parts may follow.
fn time(token: &str) -> Option<(u64, u64)> {
    let mut parts = token.split('-');
    let mut next = || parts.next()?.parse().ok();
    Some((next()?, next()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_known_by_each_of_its_ids() {
        let first = first("D1", "1700000000.000100");
        for (id, expected) in [
            ("slack-D1-1700000000-000100".into(), true),
            (later(&first, 2), true),
            ("slack-D1-1700000000-0001002".into(), false),
            ("slack-D1-1700000060-000200".into(), false),
        ] {
            assert_eq!(is_one_of(&id, &first), expected, "{id}");
        }
    }

    #[test]
    fn ids_tell_when_a_message_was_sent() {
        for (id, expected) in [
            ("slack-D1-1700000060-000200", true),
            ("slack-D1-1700000060-000200-2", true),
            ("slack-D1-1700000060-000201", true),
            ("slack-D1-1700000061-000100", true),
            ("slack-D1-1700000060-000199", false),
            ("slack-D1-1700000059-000300-2", false),
            ("slack-D12-1700000061-000100", false),
            ("slack-D2-1700000061-000100", false),
            ("5283a758-91cc-4ec0-aafe-a7552468ba5d", false),
        ] {
            assert_eq!(
                is_sent_since(id, "D1", "1700000060.000200"),
                expected,
                "{id}"
            );
        }
        let id = "slack-D1-1700000060-000200";
        assert!(!is_sent_since(id, "D1", "not a time"), "nobody knows");
    }
}
