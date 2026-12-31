// SPDX-License-Identifier: MIT OR Apache-2.0

//! The subjects under which messages are stored, one for each thread.

use crate::slack::ThreadRef;
use anyhow::Result;

/// The subjects of all threads.
pub const ALL: &str = "harnx.slack_events.*.*";
const PREFIX: &str = "harnx.slack_events.";

/// The subject of a thread's messages.
pub fn of(thread: &ThreadRef) -> Result<String> {
    Ok(format!("{PREFIX}{}", thread.subject_tokens()?))
}

/// The thread whose messages have this subject.
pub fn thread(subject: &str) -> Option<ThreadRef> {
    let (channel, ts) = subject.strip_prefix(PREFIX)?.split_once('.')?;
    let thread = ThreadRef {
        channel: channel.into(),
        ts: ts.replace('-', "."),
    };
    of(&thread).is_ok().then_some(thread)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_subject_names_one_thread() {
        let thread = ThreadRef {
            channel: "D1".into(),
            ts: "1700000000.000100".into(),
        };
        let subject = "harnx.slack_events.D1.1700000000-000100";
        assert_eq!(of(&thread).unwrap(), subject);
        assert_eq!(super::thread(subject), Some(thread));
        for (channel, ts) in [
            ("*", "1700000000.000100"),
            ("D1.x", "1700000000.000100"),
            ("", "1700000000.000100"),
            ("D1", "*"),
            ("D1", ""),
            ("D1", "1700000000"),
            ("D1", "1700000000.000100.1"),
        ] {
            let thread = ThreadRef {
                channel: channel.into(),
                ts: ts.into(),
            };
            assert!(of(&thread).is_err(), "{thread:?}");
        }
        assert_eq!(super::thread("harnx.slack_events.D1"), None);
        assert_eq!(super::thread("harnx.slack_events.D1.latest"), None);
    }
}
